//! Persistent-profile Chrome session, and the classification of what a failed
//! `/kr-api/` call actually means.
//!
//! Everything here rests on one measured fact: a real Chrome whose
//! User-Agent does not say `HeadlessChrome` clears Cloudflare on k-ruoka.fi
//! unaided, and a same-origin `fetch()` from inside the loaded page carries the
//! session cookies without any manual cookie handling.

use std::path::PathBuf;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chromiumoxide::Page;
use chromiumoxide::browser::{Browser, BrowserConfig};
use futures::StreamExt;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

mod chrome;
mod cloudflare;
mod paths;
mod rate_limit;
mod wire;

use chrome::{CHROME_ARGS, chrome_path, user_agent};
use cloudflare::{navigate_and_clear, on_shop_origin};
use paths::ensure_private_dir;
use rate_limit::{RateLimiter, min_request_interval};
use wire::{RawResponse, classify, fetch_script};

pub use paths::{default_profile_dir, default_store_path};
pub(crate) use wire::evaluate;

pub const SHOP_URL: &str = "https://www.k-ruoka.fi/kauppa";
pub const SHOP_ORIGIN: &str = "https://www.k-ruoka.fi";

/// Shared budget for the CDP close request and process exit.
const GRACEFUL_EXIT: Duration = Duration::from_secs(10);
const FORCED_EXIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchMode {
    /// Headless, for `serve`.
    Headless,
    /// Headful, for `login`. Needs an X display (see `login`'s xvfb-run re-exec).
    Headful { debug_port: u16 },
}

/// Why a `/kr-api/` call did not produce a usable answer.
///
/// [`ApiError::Cloudflare`] and [`ApiError::BrowserGone`] both relaunch against the
/// *same* profile; [`ApiError::AuthExpired`] must never touch it, or a transient failure
/// destroys a real login.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// Bot mitigation. Relaunch against the same profile dir; never delete it.
    ///
    /// Raised both by an API response that carries a Cloudflare fingerprint and by
    /// the page load itself being rejected. Both need the same remedy, so both must
    /// land here -- a block during navigation reported as [`ApiError::Other`] would
    /// silently bypass the relaunch that is the only remedy for it.
    #[error("Cloudflare blocked us: {detail}")]
    Cloudflare { detail: String },

    /// The transport to Chrome died. The browser is broken, not the login it holds, so
    /// the remedy is the same relaunch as [`ApiError::Cloudflare`].
    #[error("the browser connection was lost: {detail}")]
    BrowserGone { detail: String },

    /// The K-Plussa session is gone. Do not retry, do not touch the profile.
    #[error("K-Plussa session has expired -- run `k-ruoka-mcp login` again")]
    AuthExpired,

    /// `X-K-Build-Number` was absent or unparseable. Recoverable: the 409 that
    /// reports it carries the real value in its own `k-ruoka-build` header.
    ///
    /// Despite K-Ruoka's wording ("Client version is too old"), this does *not* mean
    /// they deployed: the header is presence-checked and must parse as a number, but
    /// the value is never compared. In practice this fires on a process's
    /// first call, before the header has been learned.
    #[error("stale X-K-Build-Number (server wants {wanted:?})")]
    StaleBuild { wanted: Option<String> },

    /// The API understood us and said no.
    #[error("K-Ruoka API error (status {status}): {message}")]
    Api { status: u16, message: String },

    /// *We* rejected the request before sending it -- a bad argument, not a K-Ruoka
    /// failure. Kept separate so the message cannot imply that K-Ruoka was asked and
    /// refused. It still reaches the caller as `isError: true` content like every
    /// other tool failure, deliberately: the model is meant to read it and try
    /// something else, which a JSON-RPC `invalid_params` does not guarantee.
    #[error("{0}")]
    InvalidRequest(String),

    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// The seam between cart logic and the browser.
///
/// Everything above this trait -- event construction, validation, the rollback of a
/// phantom add, error mapping onto MCP -- is ordinary logic that has nothing to do
/// with Chrome. Naming it lets the tests drive that logic against a fake K-Ruoka
/// instead of a real browser and a live site, which is what makes it possible to
/// test the signed-in branches at all without a login (see `tests/mcp_protocol.rs`).
///
/// Deliberately narrow: one method, the same shape as the underlying request. A
/// wider trait would start duplicating [`crate::browser::basket::Cart`].
#[async_trait::async_trait]
pub trait KrApi: Send + Sync {
    /// Named `call` rather than `api` so it cannot be confused with, or silently
    /// shadowed by, [`Session::api`].
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, ApiError>;
}

#[async_trait::async_trait]
impl KrApi for Session {
    async fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, ApiError> {
        self.api(method, path, body).await
    }
}

/// What to do about a failed attempt. Extracted from [`Session::api`]'s loop so the
/// policy can be tested exhaustively without a browser.
#[derive(Debug, PartialEq, Eq)]
enum Recovery {
    /// Cache this build number and try again.
    RefreshBuild(String),
    /// Replace the browser and try again.
    Relaunch,
    /// Not recoverable, or the one retry has been spent.
    GiveUp,
}

/// `relaunch_unavailable` / `refreshed_build` record whether that remedy is off the
/// table -- either already spent on this request (each is allowed once, so a permanent
/// failure terminates) or, for the relaunch, never permitted in the first place
/// because a human is using the browser.
fn plan_recovery(error: &ApiError, relaunch_unavailable: bool, refreshed_build: bool) -> Recovery {
    match error {
        // Only actionable when the 409 actually carried a value. Writing `None`
        // through would clobber a known-good build for the rest of the process.
        ApiError::StaleBuild {
            wanted: Some(build),
        } if !refreshed_build => Recovery::RefreshBuild(build.clone()),
        ApiError::Cloudflare { .. } | ApiError::BrowserGone { .. } if !relaunch_unavailable => {
            Recovery::Relaunch
        }
        // AuthExpired especially: retrying cannot help, and the profile must not be
        // touched over it.
        _ => Recovery::GiveUp,
    }
}

/// The browser went away because the process is stopping.
///
/// Reached two ways, and both are ordinary rather than exceptional: asking for a
/// browser after [`Session::close`], or having `close` empty the slot between
/// `ensure_live` returning and the lock being re-acquired. `Other`, so
/// [`plan_recovery`] gives up rather than retrying into a shutdown.
fn closed_underneath_us() -> ApiError {
    ApiError::Other(anyhow::anyhow!(
        "the server is shutting down; no new browser will be started"
    ))
}

/// Whether relaunching would destroy something a person is in the middle of.
///
/// Headful means `login`: the browser *is* the window the human is signing in through.
/// A relaunch closes it and the replacement gets only the poller page back, so a
/// transient block during the 15-minute poll would make a half-finished sign-in vanish
/// with no explanation while `login` kept polling to its timeout. Failing one poll is
/// the mild outcome: the next one is three seconds later. `login` protects the user's
/// *tab* from being navigated for the same reason; this protects it from teardown.
///
/// Pure, so the mapping is pinned by a test: inverting it is silent, and the cost of
/// getting it wrong is only ever paid by a human mid-password.
fn relaunch_costs_a_human_their_login(mode: LaunchMode) -> bool {
    match mode {
        LaunchMode::Headful { .. } => true,
        LaunchMode::Headless => false,
    }
}

/// Whether [`Session::relaunch`] should replace what is in the slot.
///
/// `current` is the generation now live (`None` if nothing is), `blocked` the one the
/// failed attempt used (`None` if it never got a browser). Split out for the same
/// reason as [`plan_recovery`]: the *decision* is what silently regressed, and a check
/// that needs a real browser cannot cover it. `plan_recovery` deciding `Relaunch` is
/// worth nothing if this then declines to do it.
fn should_replace(current: Option<u64>, blocked: Option<u64>) -> bool {
    match (current, blocked) {
        // Nothing live, so there is nothing to preserve and no way to be too late.
        (None, _) => true,
        // The browser that got blocked is still the live one: replace it.
        (Some(current), Some(blocked)) => current == blocked,
        // The caller never had a browser, so whatever is there arrived after it gave
        // up and is by definition fresher.
        (Some(_), None) => false,
    }
}

struct Live {
    browser: Browser,
    page: Page,
    handler: JoinHandle<()>,
    /// Which incarnation of the browser this is. Lets a caller that took a page,
    /// then hit a Cloudflare block, tell "the browser I used is still current, so
    /// I should replace it" from "someone already replaced it, so I should just
    /// retry". rmcp dispatches tool calls concurrently (measured), so without this
    /// N simultaneously-blocked calls each tear down the browser the previous one
    /// just built.
    generation: u64,
}

async fn stop_browser<B>(
    browser: &mut B,
    close_and_wait: impl AsyncFnOnce(&mut B) -> bool,
    kill: impl AsyncFnOnce(&mut B) -> bool,
) -> bool {
    tokio::time::timeout(GRACEFUL_EXIT, close_and_wait(browser))
        .await
        .unwrap_or(false)
        || tokio::time::timeout(FORCED_EXIT, kill(browser))
            .await
            .unwrap_or(false)
}

impl Live {
    /// Give Chrome time to flush cookies before forcing it to release the profile.
    async fn shutdown(mut self) -> Result<(), ApiError> {
        let exited = stop_browser(
            &mut self.browser,
            async |browser| {
                browser.close().await.is_ok() && matches!(browser.wait().await, Ok(Some(_)))
            },
            async |browser| {
                matches!(browser.try_wait(), Ok(Some(_)))
                    || matches!(browser.kill().await, Some(Ok(())))
                    || matches!(browser.try_wait(), Ok(Some(_)))
            },
        )
        .await;
        self.handler.abort();
        if !exited {
            return Err(ApiError::Other(anyhow::anyhow!(
                "Could not confirm Chrome exited"
            )));
        }
        Ok(())
    }
}

pub struct Session {
    profile: PathBuf,
    mode: LaunchMode,
    /// Derived on first use, not in `new`. Deriving it reads Chrome's version, and
    /// doing that eagerly put a Chrome probe in front of `serve`'s startup, which is
    /// meant to be instant and to not need Chrome at all until a tool is called.
    user_agent: std::sync::OnceLock<String>,
    live: Mutex<Option<Live>>,
    /// Set by [`Session::close`]. Stops a tool call that is still running from
    /// launching a browser the process is about to abandon.
    ///
    /// Only ever read or written while holding the `live` lock, which is what makes
    /// `Relaxed` sufficient and the check race-free.
    closed: AtomicBool,
    /// Unlike `closed`, set before the `live` lock is acquired so an in-progress poll can see it without the lock.
    shutting_down: AtomicBool,
    /// Set while an interactive login owns the profile. Same lock discipline as
    /// `closed`: only touched under the `live` lock.
    login_in_progress: AtomicBool,
    /// Next value for `Live::generation`.
    next_generation: AtomicU64,
    /// `X-K-Build-Number`. Learned from any `/kr-api/` response's `k-ruoka-build`
    /// header, including the 409 we get for not having sent it yet.
    build: Mutex<Option<String>>,
    /// Keeps request volume well below ordinary browsing, whatever the caller does.
    limiter: RateLimiter,
    /// Last time something touched this session's browser path.
    last_activity: StdMutex<Instant>,
    /// Browser operations currently in flight.
    active_browser_ops: AtomicUsize,
}

struct BrowserActivity<'a> {
    session: &'a Session,
}

impl Drop for BrowserActivity<'_> {
    fn drop(&mut self) {
        *self.session.last_activity.lock().unwrap() = Instant::now();
        self.session
            .active_browser_ops
            .fetch_sub(1, Ordering::Relaxed);
    }
}

impl Session {
    pub fn new(profile: impl Into<PathBuf>, mode: LaunchMode) -> Result<Self> {
        let profile = profile.into();
        ensure_private_dir(&profile)?;
        Ok(Self {
            profile,
            mode,
            user_agent: std::sync::OnceLock::new(),
            live: Mutex::new(None),
            closed: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            login_in_progress: AtomicBool::new(false),
            next_generation: AtomicU64::new(0),
            build: Mutex::new(None),
            limiter: RateLimiter::new(min_request_interval()),
            last_activity: StdMutex::new(Instant::now()),
            active_browser_ops: AtomicUsize::new(0),
        })
    }

    async fn begin_browser_activity(&self) -> BrowserActivity<'_> {
        let _guard = self.live.lock().await;
        self.active_browser_ops.fetch_add(1, Ordering::Relaxed);
        *self.last_activity.lock().unwrap() = Instant::now();
        BrowserActivity { session: self }
    }

    /// The User-Agent this session presents to Cloudflare.
    ///
    /// Exposed because it is the single load-bearing fact here: a string
    /// containing `HeadlessChrome` is blocked outright, one without it is served the
    /// real shop. The spike prints it so a reader can see *why* the page loaded, and
    /// so a regression in `user_agent()` shows up as evidence rather than as a bare
    /// "Cloudflare blocked us".
    pub fn user_agent(&self) -> Result<&str> {
        if let Some(ua) = self.user_agent.get() {
            return Ok(ua);
        }
        // Two callers racing here both derive the same string, and `get_or_init` keeps
        // whichever lands first. Failure is deliberately not cached: a missing Chrome is
        // worth retrying once the user installs one.
        let derived = user_agent()?;
        Ok(self.user_agent.get_or_init(|| derived))
    }

    /// Seed or clear the cached `X-K-Build-Number`.
    ///
    /// Normally it is learned automatically from any `/kr-api/` response header.
    /// This exists so the stale-build retry can be exercised deliberately (see
    /// `probe --build=<value>`) rather than only on a cold start.
    pub async fn set_build(&self, build: Option<String>) {
        *self.build.lock().await = build;
    }

    /// Launch the browser and park it on the shop page with Cloudflare cleared.
    /// Idempotent; a session that is already live and still on k-ruoka.fi is left
    /// alone, because relaunching per call would be slow and would fight over the
    /// profile's single-instance lock.
    async fn ensure_live(&self) -> Result<(), ApiError> {
        let mut guard = self.live.lock().await;
        self.refuse_if_unavailable()?;
        if let Some(live) = guard.as_ref() {
            // Cheap liveness probe: a dead browser fails this, a live one on the
            // wrong URL just needs re-navigating.
            match live.page.url().await {
                // Prefix alone would accept `www.k-ruoka.fi.example.net` as arrived.
                Ok(Some(url)) if on_shop_origin(&url) => return Ok(()),
                Ok(_) => {
                    // Tear the browser down if re-navigating fails. Leaving a blocked
                    // one in the slot is what broke the relaunch: `attempt_once` has
                    // no generation to attribute the failure to, so `relaunch` would
                    // find a browser it could not match and no-op, spending the one
                    // permitted retry on nothing. Matches the fresh-launch path below.
                    if let Err(e) = navigate_and_clear(&live.page, &self.shutting_down).await {
                        if let Some(dead) = guard.take() {
                            dead.shutdown().await?;
                        }
                        return Err(e);
                    }
                    return Ok(());
                }
                Err(_) => {
                    // Browser is gone; fall through and relaunch.
                    if let Some(dead) = guard.take() {
                        dead.shutdown().await?;
                        self.refuse_if_unavailable()?;
                    }
                }
            }
        }

        let live = self.launch().await.map_err(ApiError::Other)?;
        if let Err(e) = navigate_and_clear(&live.page, &self.shutting_down).await {
            live.shutdown().await?;
            return Err(e);
        }
        *guard = Some(live);
        Ok(())
    }

    async fn launch(&self) -> Result<Live> {
        let mut builder = BrowserConfig::builder()
            .chrome_executable(chrome_path())
            .user_data_dir(&self.profile)
            .no_sandbox();
        builder = match self.mode {
            LaunchMode::Headless => builder.new_headless_mode(),
            LaunchMode::Headful { debug_port } => builder.with_head().port(debug_port),
        };
        let config = builder
            .disable_default_args()
            .args(CHROME_ARGS.iter().copied())
            .arg(format!("user-agent={}", self.user_agent()?))
            .window_size(1440, 900)
            .build()
            .map_err(|e| anyhow::anyhow!("building BrowserConfig: {e}"))?;

        let (browser, mut handler) = Browser::launch(config).await.with_context(|| {
            format!(
                "launching Chrome against profile {}. A Chrome left over from an \
                 earlier run can hold the profile's lock -- check for one \
                 (pkill -f {}) before considering the profile itself broken, because \
                 it holds your login and re-running `login` is the only way back.",
                self.profile.display(),
                self.profile.display()
            )
        })?;
        let handler = tokio::spawn(async move { while handler.next().await.is_some() {} });
        let page = browser.new_page("about:blank").await?;
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed);
        // Same reasoning as the retry lines: a relaunch that silently no-ops is
        // otherwise indistinguishable from one that worked, and that is exactly how
        // the generation-sentinel bug survived. "relaunching..." with no launch after
        // it is now visibly a lie.
        eprintln!("k-ruoka-mcp: launched browser generation {generation}");
        Ok(Live {
            browser,
            page,
            handler,
            generation,
        })
    }

    /// The page to run a fetch on, plus the browser generation it belongs to.
    /// Launches if needed.
    ///
    /// The slot can legitimately be empty by the time the lock is re-acquired: a
    /// concurrent [`Session::close`] is exactly the interleaving `refuse_if_closed`
    /// handles in the other order. This used to `expect`, which turned that ordering
    /// into a panic inside a spawned tool task -- and asserted an invariant that
    /// `close` can break by design.
    async fn current_page(&self) -> Result<(Page, u64), ApiError> {
        self.ensure_live().await?;
        let guard = self.live.lock().await;
        let live = guard.as_ref().ok_or_else(closed_underneath_us)?;
        Ok((live.page.clone(), live.generation))
    }

    /// Open an additional tab that this `Session` does not manage.
    ///
    /// `login` needs this. The session's own page is where API calls run, and
    /// `ensure_live` will navigate it back to the shop whenever it finds it on
    /// another origin. Signing in goes via `login.kesko.fi`, a different origin --
    /// so if the human were driving the session's page, the poller would yank it
    /// back to `/kauppa` every few seconds, mid-login. Give them their own tab.
    pub async fn open_extra_page(&self, url: &str) -> Result<Page> {
        let _activity = self.begin_browser_activity().await;
        self.ensure_live().await?;
        let guard = self.live.lock().await;
        // See `current_page`: a concurrent `close` can empty the slot legitimately.
        let browser = &guard.as_ref().ok_or_else(closed_underneath_us)?.browser;
        Ok(browser.new_page(url).await?)
    }

    /// The session's own page, for callers that need to poke at the DOM.
    pub async fn with_page<T, F, Fut>(&self, f: F) -> Result<T>
    where
        F: FnOnce(Page) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let _activity = self.begin_browser_activity().await;
        self.ensure_live().await?;
        let page = {
            let guard = self.live.lock().await;
            // See `current_page`: a concurrent `close` can empty the slot legitimately.
            guard
                .as_ref()
                .ok_or_else(closed_underneath_us)?
                .page
                .clone()
        };
        f(page).await
    }

    /// Tear down the browser so Chrome flushes cookies into the profile.
    ///
    /// Dropping it instead kills the process, and an unflushed profile is exactly
    /// how a login silently fails to persist.
    /// Ask every in-flight wait to give up, without awaiting anything.
    ///
    /// Separate from [`Session::close`] because shutdown has to stop a login first, and
    /// that await can itself be queued behind the `live` lock this flag releases.
    pub fn signal_shutdown(&self) {
        self.shutting_down.store(true, Ordering::Relaxed);
    }

    pub async fn close(&self) -> Result<()> {
        // Deliberately before the lock attempt; see `shutting_down`'s field docs.
        self.signal_shutdown();
        let mut guard = self.live.lock().await;
        // Before the teardown, so a tool call still in flight cannot slip a fresh
        // launch in behind us. On the signal path `serve` calls this and then
        // `std::process::exit(0)`, which runs no destructors -- so a Chrome launched
        // after this point is simply orphaned, holding the profile's SingletonLock
        // and making the next `serve` fail to launch.
        self.closed.store(true, Ordering::Relaxed);
        if let Some(live) = guard.take() {
            live.shutdown().await?;
        }
        Ok(())
    }

    /// Hand the profile over to an interactive login, and stop serving until it is done.
    ///
    /// A profile directory supports exactly one Chrome (`SingletonLock`), so a headful
    /// login browser cannot coexist with this session's headless one. Rather than teach
    /// `serve` to run headful, it lets go entirely: shut the browser down, refuse to
    /// launch another, and let the login process own the profile meanwhile. The login
    /// writes its cookies there, and the next tool call relaunches into them.
    pub async fn release_for_login(&self) -> Result<(), ApiError> {
        let _activity = self.begin_browser_activity().await;
        let mut guard = self.live.lock().await;
        self.refuse_if_unavailable()?;
        if let Some(live) = guard.take() {
            live.shutdown().await?;
            self.refuse_if_unavailable()?;
        }
        self.login_in_progress.store(true, Ordering::Relaxed);
        Ok(())
    }

    /// Start serving again after [`Session::release_for_login`], whatever the outcome.
    ///
    /// Deliberately does not relaunch: the browser comes back lazily on the next tool
    /// call, which is also when a fresh login would be picked up.
    pub async fn resume_after_login(&self) {
        let _guard = self.live.lock().await;
        self.login_in_progress.store(false, Ordering::Relaxed);
    }

    /// Close an idle browser generation without marking the session closed forever.
    ///
    /// Returns true when a live browser was shut down.
    pub async fn close_if_idle(&self, timeout: Duration) -> Result<bool> {
        if timeout.is_zero() || self.active_browser_ops.load(Ordering::Relaxed) != 0 {
            return Ok(false);
        }
        if self.last_activity.lock().unwrap().elapsed() < timeout {
            return Ok(false);
        }
        let mut guard = self.live.lock().await;
        if self.active_browser_ops.load(Ordering::Relaxed) != 0 {
            return Ok(false);
        }
        if self.last_activity.lock().unwrap().elapsed() < timeout {
            return Ok(false);
        }
        if let Some(live) = guard.take() {
            live.shutdown().await?;
            *self.last_activity.lock().unwrap() = Instant::now();
            return Ok(true);
        }
        Ok(false)
    }

    /// Must be called while holding the `live` lock.
    fn refuse_if_unavailable(&self) -> Result<(), ApiError> {
        // Checked ahead of `closed` because `close` sets this before it even tries for the lock.
        if self.shutting_down.load(Ordering::Relaxed) {
            return Err(closed_underneath_us());
        }
        if self.closed.load(Ordering::Relaxed) {
            return Err(closed_underneath_us());
        }
        if self.login_in_progress.load(Ordering::Relaxed) {
            return Err(ApiError::InvalidRequest(
                "a login is in progress and it owns the browser profile until it \
                 finishes. Call login_status to see how it is going, or cancel_login to \
                 give up, then retry."
                    .to_string(),
            ));
        }
        Ok(())
    }

    /// Relaunch against the same profile directory. The remedy for both a Cloudflare
    /// block and a dead browser. It deliberately does not delete anything: the profile
    /// holds a real credential, so it must survive rather than being cleared.
    /// Replace the browser generation `blocked` -- unless someone already has.
    /// `None` means the caller had no browser to blame, so anything currently in the
    /// slot is by definition newer and there is nothing to do.
    ///
    /// Holds the lock across the whole teardown-and-relaunch so two callers cannot
    /// interleave, and no-ops when the current browser is already newer than the
    /// one that got blocked. Together those turn a wave of N concurrent blocked
    /// calls into exactly one relaunch.
    async fn relaunch(&self, blocked: Option<u64>) -> Result<(), ApiError> {
        let mut guard = self.live.lock().await;
        self.refuse_if_unavailable()?;
        if !should_replace(guard.as_ref().map(|live| live.generation), blocked) {
            return Ok(());
        }
        if let Some(dead) = guard.take() {
            dead.shutdown().await?;
            self.refuse_if_unavailable()?;
        }
        let live = self.launch().await.map_err(ApiError::Other)?;
        if let Err(e) = navigate_and_clear(&live.page, &self.shutting_down).await {
            live.shutdown().await?;
            return Err(e);
        }
        *guard = Some(live);
        Ok(())
    }

    /// Call a `/kr-api/` endpoint from inside the page, retrying the two failures
    /// that are known to be recoverable.
    pub async fn api(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, ApiError> {
        let _activity = self.begin_browser_activity().await;
        let mut relaunched = false;
        let mut refreshed_build = false;
        let relaunch_would_hurt = relaunch_costs_a_human_their_login(self.mode);
        loop {
            let (generation, result) = self.attempt_once(method, path, body).await;
            let error = match result {
                Ok(value) => return Ok(value),
                Err(e) => e,
            };
            match plan_recovery(&error, relaunched || relaunch_would_hurt, refreshed_build) {
                Recovery::RefreshBuild(build) => {
                    refreshed_build = true;
                    // stderr is free -- `serve` owns stdout for JSON-RPC. Retries
                    // are invisible otherwise, which makes a green test that never
                    // actually exercised one indistinguishable from a real pass.
                    eprintln!("k-ruoka-mcp: build number was stale, retrying with {build}");
                    *self.build.lock().await = Some(build);
                }
                Recovery::Relaunch => {
                    relaunched = true;
                    eprintln!(
                        "k-ruoka-mcp: {error}; relaunching the browser against the \
                         same profile (never deleting it) and retrying once"
                    );
                    self.relaunch(generation).await?;
                }
                Recovery::GiveUp => return Err(error),
            }
        }
    }

    /// One attempt: get a page, then make the request on it.
    ///
    /// Returns a tuple rather than a `Result` **on purpose**. Getting the page can
    /// fail with a Cloudflare block or a dead browser, which is where a refused page
    /// load and a dropped transport are both detected, so this
    /// signature is what stops a future `?` from routing that failure past the retry
    /// loop. It has happened twice, by two different routes, both times
    /// while the classification itself was fully unit-tested. With no `Result` to
    /// return early from, the mistake is no longer expressible here.
    ///
    /// The generation is the browser incarnation the attempt used, so a block can be
    /// attributed to it and a relaunch can no-op if someone else already replaced it.
    /// `None` means there was no live browser to attribute the failure to -- which is
    /// deliberately *not* a number, because every number is a real generation. It was
    /// spelled `0` once, and since `next_generation` starts at 0 that is the first
    /// browser: after a single relaunch, `relaunch(0)` compared 1 against 0, decided
    /// someone else had already replaced the browser, and returned having done
    /// nothing -- while the "relaunching" line had already gone to stderr. The retry
    /// was then spent on the same blocked browser.
    async fn attempt_once(
        &self,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> (Option<u64>, Result<serde_json::Value, ApiError>) {
        match self.current_page().await {
            Ok((page, generation)) => (
                Some(generation),
                self.api_once(&page, method, path, body).await,
            ),
            Err(e) => (None, Err(e)),
        }
    }

    async fn api_once(
        &self,
        page: &Page,
        method: &str,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<serde_json::Value, ApiError> {
        let build = self.build.lock().await.clone();

        // Immediately before the request leaves, so a retry is spaced from the attempt
        // it is retrying rather than firing straight back at a server that just refused.
        self.limiter.acquire().await;

        let expr = fetch_script(method, path, body, build.as_deref());
        let value = evaluate(page, &expr).await?;
        let raw: RawResponse = value
            .into_value()
            .context("unexpected shape from the in-page fetch helper")
            .map_err(ApiError::Other)?;

        // Learn the build number from any response that carries it, so the very
        // first call of a process bootstraps itself off its own 409.
        if let Some(b) = &raw.build {
            let mut slot = self.build.lock().await;
            if slot.as_deref() != Some(b.as_str()) {
                *slot = Some(b.clone());
            }
        }

        classify(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn stalled_shutdown_bounds_both_phases() {
        let start = tokio::time::Instant::now();
        let mut forced = false;
        let exited = stop_browser(
            &mut forced,
            async |_| std::future::pending().await,
            async |flag| {
                *flag = true;
                std::future::pending().await
            },
        )
        .await;
        assert!(forced);
        assert!(!exited);
        assert_eq!(start.elapsed(), GRACEFUL_EXIT + FORCED_EXIT);
    }

    #[tokio::test(start_paused = true)]
    async fn only_failed_exits_need_forced_cleanup() {
        for graceful in [true, false] {
            let mut forced = false;
            assert!(
                stop_browser(
                    &mut forced,
                    async |_| graceful,
                    async |flag| {
                        *flag = true;
                        true
                    },
                )
                .await
            );
            assert_eq!(forced, !graceful);
        }
    }

    fn cf() -> ApiError {
        ApiError::Cloudflare {
            detail: "blocked".into(),
        }
    }

    fn browser_gone() -> ApiError {
        ApiError::BrowserGone {
            detail: "connection reset".into(),
        }
    }

    /// A Cloudflare block gets exactly one relaunch, from either failure site.
    #[test]
    fn a_cloudflare_block_is_relaunched_once_then_given_up_on() {
        assert_eq!(plan_recovery(&cf(), false, false), Recovery::Relaunch);
        assert_eq!(plan_recovery(&cf(), true, false), Recovery::GiveUp);
    }

    /// A dead browser gets the same one-shot relaunch budget as a Cloudflare block.
    #[test]
    fn a_dead_browser_is_relaunched_once_then_given_up_on() {
        assert_eq!(
            plan_recovery(&browser_gone(), false, false),
            Recovery::Relaunch
        );
        assert_eq!(
            plan_recovery(&browser_gone(), true, false),
            Recovery::GiveUp
        );
    }

    #[test]
    fn a_stale_build_is_refreshed_once_then_given_up_on() {
        let stale = ApiError::StaleBuild {
            wanted: Some("31844".into()),
        };
        assert_eq!(
            plan_recovery(&stale, false, false),
            Recovery::RefreshBuild("31844".into())
        );
        assert_eq!(plan_recovery(&stale, false, true), Recovery::GiveUp);
    }

    /// Cold start sends no build header at all, which is the common way the
    /// stale-build retry actually fires -- not a K-Ruoka deploy. Without a value
    /// there is nothing to heal with, and writing `None` through would clobber a
    /// known-good build number for the rest of the process.
    #[test]
    fn a_stale_build_carrying_no_value_is_not_retryable() {
        let e = ApiError::StaleBuild { wanted: None };
        assert_eq!(plan_recovery(&e, false, false), Recovery::GiveUp);
    }

    /// Needs no Chrome: the lock is held by the test itself, standing in for a poll mid-challenge.
    #[tokio::test]
    async fn close_signals_shutdown_before_it_can_get_the_lock() {
        let profile =
            std::env::temp_dir().join(format!("k-ruoka-shutdown-flag-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&profile);
        let session = std::sync::Arc::new(Session::new(&profile, LaunchMode::Headless).unwrap());

        let guard = session.live.lock().await;
        let closing = {
            let session = std::sync::Arc::clone(&session);
            tokio::spawn(async move { session.close().await })
        };

        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.shutting_down.load(Ordering::Relaxed) {
            assert!(
                Instant::now() < deadline,
                "close did not set shutting_down while this test still held the live lock"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        drop(guard);
        closing.await.unwrap().unwrap();
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[tokio::test]
    async fn idle_close_is_a_noop_without_a_live_browser() {
        let profile =
            std::env::temp_dir().join(format!("k-ruoka-idle-close-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&profile);
        let session = Session::new(&profile, LaunchMode::Headless).unwrap();

        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(
            !session
                .close_if_idle(Duration::from_millis(1))
                .await
                .unwrap()
        );

        let _ = std::fs::remove_dir_all(&profile);
    }

    #[tokio::test]
    async fn idle_close_waits_while_an_operation_is_in_flight() {
        let profile =
            std::env::temp_dir().join(format!("k-ruoka-idle-activity-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&profile);
        let session = Session::new(&profile, LaunchMode::Headless).unwrap();

        let activity = session.begin_browser_activity().await;
        tokio::time::sleep(Duration::from_millis(5)).await;
        assert!(
            !session
                .close_if_idle(Duration::from_millis(1))
                .await
                .unwrap()
        );
        drop(activity);
        assert_eq!(session.active_browser_ops.load(Ordering::Relaxed), 0);

        let _ = std::fs::remove_dir_all(&profile);
    }

    /// `serve` must be able to recover from a block; `login` must not, because the
    /// browser is the window someone is typing a password into.
    #[test]
    fn only_headless_may_relaunch_out_from_under_the_browser() {
        assert!(!relaunch_costs_a_human_their_login(LaunchMode::Headless));
        assert!(relaunch_costs_a_human_their_login(LaunchMode::Headful {
            debug_port: 9222
        }));

        // And the flag really does suppress the relaunch once set.
        let block = ApiError::Cloudflare {
            detail: "page load rejected".into(),
        };
        assert_eq!(plan_recovery(&block, false, false), Recovery::Relaunch);
        assert_eq!(plan_recovery(&block, true, false), Recovery::GiveUp);
    }

    /// The de-duplication that turns a wave of N blocked calls into one relaunch.
    #[test]
    fn only_the_browser_that_got_blocked_is_replaced() {
        // The blocked browser is still live: this caller is the one that should act.
        assert!(should_replace(Some(7), Some(7)));
        // Someone else already replaced it, so doing it again would tear down the
        // browser they just built. This is the whole point of the generation.
        assert!(!should_replace(Some(8), Some(7)));
        // Nothing live: launch, whoever was blocked.
        assert!(should_replace(None, Some(7)));
        assert!(should_replace(None, None));
    }

    /// The regression this signature exists to prevent, pinned.
    ///
    /// "No browser to blame" used to be spelled `0`. Since generations start at 0 that
    /// is the *first* browser, so after a single relaunch the comparison was 1 against
    /// 0 -- read as "someone else already replaced it" -- and the relaunch silently
    /// did nothing, having already announced itself on stderr. The retry was then
    /// spent against the same blocked browser.
    ///
    /// With `Option` the two cases cannot be confused: generation 0 is a browser,
    /// `None` is the absence of one, and they behave differently here.
    #[test]
    fn no_browser_to_blame_is_not_the_same_as_generation_zero() {
        // The old sentinel, read as a real generation: correctly declines, because
        // generation 0 really has been superseded by 1.
        assert!(!should_replace(Some(1), Some(0)));
        // What that case actually meant. Nothing live is the state `ensure_live` now
        // leaves behind when navigation is blocked, so the relaunch does happen.
        assert!(should_replace(None, None));
        // And generation 0 is an ordinary generation in every other respect.
        assert!(should_replace(Some(0), Some(0)));
    }

    /// Retrying cannot fix an expired session, and the profile must not be touched
    /// over one. This is the distinction the whole error enum exists for.
    #[test]
    fn auth_expiry_and_plain_api_errors_are_never_retried() {
        assert_eq!(
            plan_recovery(&ApiError::AuthExpired, false, false),
            Recovery::GiveUp
        );
        assert_eq!(
            plan_recovery(
                &ApiError::Api {
                    status: 404,
                    message: "nope".into()
                },
                false,
                false
            ),
            Recovery::GiveUp
        );
        assert_eq!(
            plan_recovery(&ApiError::InvalidRequest("bad".into()), false, false),
            Recovery::GiveUp
        );
    }
}
