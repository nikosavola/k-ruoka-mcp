# Contributing

## Development Setup

```bash
just install
```

That installs the git hooks and fetches dependencies. `cargo build --release` builds the
binary into `./target/release/k-ruoka-mcp`. `just` on its own lists every
recipe, grouped.

## Running tests

```bash
just test        # hermetic: no network, no Chrome, ~2s
just test-live   # against the real site, scratch profile, anonymous basket
just coverage    # summary, with a floor so it fails on regression
```

`just test-account` also exists. It uses a real K-Plussa login and briefly adds and
removes one item in a real cart, so it asks for confirmation and is gated behind
`K_RUOKA_ACCOUNT_TEST=1`. You do not need it to contribute.

## Running linting & formatting (pre-commit)

```bash
just pre-commit
just deny        # advisories, licences and duplicate crates, per deny.toml
```

The lint policy lives in `[lints]` in `Cargo.toml`: Clippy's pedantic group plus a few
picks. To silence a lint at one site, use `#[expect(lint, reason = "...")]`, not
`#[allow]`, so the exception goes away once the code no longer needs it.

## Things worth knowing before you change anything

Several things that look like bugs are deliberate, and the comments say why. Three that
catch people out:

1. **"It returned 200" proves nothing.** This API answers `200` for adding a quantity of
   zero, removing an item that does not exist, and adding an EAN it has never heard of.
   Check the *result*, not the status. Every guard in `basket.rs` exists because of that.
2. **The Cloudflare recovery path has rotted three times.** Each time it looked correct
   and each time the recovery silently did not happen. If you refactor `Session::api`,
   keep its three safeguards: the tuple return so a stray `?` cannot skip the match, the
   `Option<u64>` generation so "no browser" cannot be mistaken for one, and the launch
   log so a no-op relaunch is visible.
3. **Never delete the browser profile.** It holds the user's login.

## Tests

New tests belong in one of these layers:

| Layer | Covers | Needs |
|---|---|---|
| unit, in `src/` | error classification, the retry and relaunch decisions, parsing, JS escaping | nothing |
| protocol, `tests/mcp_protocol.rs` | every tool over a real in-process MCP connection, against a fake K-Ruoka | nothing |
| shutdown, `tests/shutdown.rs` | that a signalled `serve` exits cleanly | nothing |
| live anonymous, `tests/live_e2e.rs` | the same tools against the real site | network and Chrome |
| live account, `tests/account_e2e.rs` | that writes land in the account's own cart | network, Chrome and a real login |

The protocol tests run the real `CartServer` over `tokio::io::duplex`, so requests go
through JSON-RPC framing, rmcp routing and argument parsing just as for a real client.
Only the browser is faked, at the `KrApi` seam. That makes them fast and repeatable, and
lets them reach states an anonymous session never sees: a signed-in account, an expired
session, a Cloudflare block.

For a read-only latency sample, run `K_RUOKA_PROFILE=$(mktemp -d) cargo test --test shopping_latency -- --ignored --nocapture`. The first single search includes browser startup. Set `K_RUOKA_BENCH_PREWARM=1` to time page startup separately before the first search. The three-query batch uses the same browser. Each case reports the first call separately from the median and range of five repeats, with normal request spacing. To include order history, set `K_RUOKA_BENCH_HISTORY=1` and point `K_RUOKA_PROFILE` to an idle signed-in profile. The benchmark prints timings only.

Two habits worth keeping:

- **Assert on the request sent, not just the result returned.** A bug that set the wrong
  unit produced a perfectly plausible cart and a wrong request.
- **Check that a new test can fail.** Reintroduce the bug and watch it catch it. Every
  guard here was verified that way.

## Working against the live site

The live suite is where the claims about K-Ruoka's API are pinned. Re-run it when K-Ruoka
changes their frontend instead of trusting the notes:

```bash
cargo test --test live_e2e -- --ignored --nocapture
```

Two binaries help with the live site. Both default to a scratch profile instead of your
real login.
`probe` goes through the same `Session` as the server, so what it sees is what the server
gets.

```bash
cargo run --bin spike     # re-runs the baseline browser and Cloudflare checks
cargo run --bin probe -- POST /kr-api/basket/active '{"storeId":"N137"}'

# drive the recovery paths on purpose
cargo run --bin probe -- --drop-clearance POST /kr-api/basket/active '{"storeId":"N137"}'
cargo run --bin probe -- --build=1        POST /kr-api/basket/active '{"storeId":"N137"}'
```

`K_RUOKA_USER_AGENT` is the way to provoke a Cloudflare block on purpose.

## How failures are handled

The server sorts failures before it retries, because one of them must never touch the
profile:

| Condition | Response |
|---|---|
| Cloudflare block: `cf-mitigated`, a challenge page, or the shop page refused | Relaunch against the same profile, once. Never delete it. |
| `401` or `"Token renewal error - reload"` | The session expired. No retry, profile untouched, the user is told to run `login`. |
| `409` `"Client version is too old - reload"` | Re-read the build number from that response and retry once. |
| Chrome won't start with the profile at all | Say the profile may be corrupt and that deleting it means signing in again. Never delete it. |

The two `"- reload"` messages look almost the same and mean opposite things, so they are
matched exactly. Both retries log a line to stderr, since stdout carries JSON-RPC.

Two things were measured, not assumed:

- The `409` happens on a cold start, not after a deploy. `X-K-Build-Number` must be
  present and numeric, but K-Ruoka never compares the value. `1` and `99999999` both
  pass. It fires on a process's first call, before the header is known.
- Losing `cf_clearance` does not trigger the Cloudflare branch. Requests still succeed
  without it. What triggers it is K-Ruoka refusing the browser fingerprint.

Tool errors go back as normal tool results with `isError: true`, not as JSON-RPC errors.
A client may treat a protocol error as a transport failure, and then the model never sees
the message, which is the part that tells it what to do.

Arguments K-Ruoka would accept but that do nothing useful are rejected up front: a
quantity of 0 or less on `add_to_cart`, a negative one on `update_cart_item`, and an EAN
K-Ruoka has no record of. K-Ruoka would answer the first with `200`, and the last by
adding a placeholder called *Unknown product*, which the server rolls back.

## Scope

Checkout is deliberately out of scope and will stay that way. Nothing in this project
should be able to place an order or spend money.

## Versioning

[ZeroVer](https://0ver.org/): the version stays on `0.x` and the tool surface may change
between releases. Bumping `version` in `Cargo.toml` on `main` is what cuts a release, so
treat that edit as the release itself. `pyproject.toml` reads the version from there.

## AI Usage Policy

The use of AI tools to accelerate your development workflow, whether for prototyping,
writing tests, or improving documentation, is **encouraged**.

However, as a contributor, you remain **fully responsible** for the code and content you
submit. Please ensure the following:

1. **No "AI Slop"**: Do not submit unreviewed, low-quality, or redundant AI-generated
   content.
1. **Verify & Test**: All AI-generated code must be reviewed, tested, and verified to work
   as intended.
1. **Maintainability**: The content must be clear, idiomatic, and maintainable by a human.

One project-specific addition: this codebase distinguishes what was **measured** from what
was assumed, and that distinction is load-bearing. Do not state a behaviour of K-Ruoka's
API that you have not verified against the live site, and do not let a model infer one
that nobody checked.
