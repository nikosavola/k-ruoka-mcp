<p align="center">
  <img src="https://raw.githubusercontent.com/nikosavola/k-ruoka-mcp/main/.github/logo.svg" alt="k-ruoka-mcp" width="375">
</p>

---

[![PyPI version](https://img.shields.io/pypi/v/k-ruoka-mcp.svg)](https://pypi.org/project/k-ruoka-mcp/)
[![CI](https://github.com/nikosavola/k-ruoka-mcp/actions/workflows/ci.yml/badge.svg)](https://github.com/nikosavola/k-ruoka-mcp/actions/workflows/ci.yml)
[![codecov](https://codecov.io/gh/nikosavola/k-ruoka-mcp/graph/badge.svg)](https://codecov.io/gh/nikosavola/k-ruoka-mcp)
[![Quality gate status](https://sonarcloud.io/api/project_badges/measure?project=nikosavola_k-ruoka-mcp&metric=alert_status)](https://sonarcloud.io/summary/new_code?id=nikosavola_k-ruoka-mcp)
[![License](https://img.shields.io/badge/License-Apache%202.0-blue.svg)](https://opensource.org/licenses/Apache-2.0)
&nbsp;&nbsp;&nbsp;
[![en](https://img.shields.io/badge/lang-%F0%9F%87%AC%F0%9F%87%A7_en-red.svg)](https://github.com/nikosavola/k-ruoka-mcp/blob/main/README.md)
[![fi](https://img.shields.io/badge/lang-%F0%9F%87%AB%F0%9F%87%AE_fi-blue.svg)](https://github.com/nikosavola/k-ruoka-mcp/blob/main/README.fi.md)
[![sv](https://img.shields.io/badge/lang-%F0%9F%87%B8%F0%9F%87%AA_sv-yellow.svg)](https://github.com/nikosavola/k-ruoka-mcp/blob/main/README.sv.md)

An MCP server that lets an AI assistant manage the shopping cart of your own
[K-Ruoka](https://www.k-ruoka.fi) account. It can search products, read the cart, add and
remove items, change quantities, read saved shopping lists and look up past orders.

It has no checkout. Nothing here can place an order or spend money.

> [!IMPORTANT]
> Use it only with your own account. K-Ruoka's terms allow the service only for a
> customer's *own personal private use*, and Kesko can restrict or close an account at its
> own discretion. The risk is yours. Read the [terms of service](#terms-of-service) section
> first.

## How it works

K-Ruoka has no public API. The cart sits behind a private API that accepts only the
browser's cookies. So the server drives a real Chrome over the DevTools Protocol, keeps a
browser profile on disk, and sends each API call as a `fetch()` from inside the loaded
page. The browser adds the cookies itself.

The site is behind Cloudflare. To get through, the User-Agent only has to leave out the
word `HeadlessChrome`.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="https://raw.githubusercontent.com/nikosavola/k-ruoka-mcp/main/.github/diagrams/architecture-dark.svg">
  <img src="https://raw.githubusercontent.com/nikosavola/k-ruoka-mcp/main/.github/diagrams/architecture-light.svg" alt="The MCP client talks JSON-RPC to k-ruoka-mcp, which drives Chrome over CDP. Chrome uses the saved profile and calls the K-Ruoka API with same-origin fetch().">
</picture>

## Install

You need Google Chrome. The server looks for it where your platform usually installs it,
and `K_RUOKA_CHROME` points it somewhere else.

The easiest way to run the server is `uvx`, which needs no separate install step. The PyPI
package holds a prebuilt binary and no Python code, so you don't need Rust. You can also
install it with cargo.

```sh
cargo binstall k-ruoka-mcp   # prebuilt binary
cargo install k-ruoka-mcp    # builds from source, needs Rust 1.88 or newer
```

Each [GitHub release](https://github.com/nikosavola/k-ruoka-mcp/releases) also has the
binaries for Linux, macOS and Windows, with a `SHA256SUMS` file.

<details>
<summary>Docker</summary>

The image is `ghcr.io/nikosavola/k-ruoka-mcp`. Keep the login in a named volume, or every
run starts signed out. Sign in once:

```sh
docker run -it --rm \
  -v k-ruoka-profile:/home/k-ruoka/.local/share/k-ruoka-mcp \
  -p 127.0.0.1:9222:9222 \
  ghcr.io/nikosavola/k-ruoka-mcp login --port 9222
```

A container has no screen, so `login` prints an `ssh` command and a `chrome://inspect`
address instead of opening a window. The `ssh` line names the container's hostname.
Replace it with the Docker host, or with `localhost` if Docker runs on your own machine.

Then register the server with the same volume:

```json
{
  "mcpServers": {
    "k-ruoka-cart": {
      "command": "docker",
      "args": [
        "run", "-i", "--rm",
        "-v", "k-ruoka-profile:/home/k-ruoka/.local/share/k-ruoka-mcp",
        "ghcr.io/nikosavola/k-ruoka-mcp"
      ]
    }
  }
}
```

Publish the debug port on `127.0.0.1` only. The port has no password, so anyone who can
reach it can drive the browser. To let the assistant sign you in with `start_login`, add
`-p 127.0.0.1:9222:9222` to the arguments above. It has to be there from the start,
because a running container can't publish a new port.

`just docker-login` and `just docker-serve` do the same with a locally built image.

</details>

## Setup

### 1. Sign in

Run `uvx k-ruoka-mcp login`. Or register the server first and ask your assistant to sign
you in.

A browser opens on k-ruoka.fi. Click *Kirjaudu* and sign in as usual. The server notices
the login and closes the browser. It never types or sees your password.

Two tabs open. Use the one called *Tuotteet | K-Ruoka Verkkokauppa*. The other one, marked
`[k-ruoka-mcp] poller`, watches for the login and keeps loading other pages.

On a machine with no screen, `login` prints an `ssh` command and a `chrome://inspect`
address instead. Use them to reach the browser from your own computer. On Linux without a
display, `login` needs `xvfb-run`.

The login is saved in a `k-ruoka-mcp/profile` folder in your platform's data folder, such
as `~/.local/share` on Linux. `K_RUOKA_PROFILE` moves it. **Treat this folder like a
password.** Run `login` again when the session expires.

### 2. Register the server

```json
{
  "mcpServers": {
    "k-ruoka-cart": {
      "command": "uvx",
      "args": ["k-ruoka-mcp"]
    }
  }
}
```

Chrome starts only on the first tool call, so the server costs nothing until you use it.

## Remote clients (Streamable HTTP)

The default remains stdio. To serve MCP over HTTP instead:

```sh
k-ruoka-mcp serve --transport streamable-http --http-host 127.0.0.1 --http-port 8080
```

`POST /mcp` uses the SDK's stateless transport and JSON responses. It does not issue
an MCP session id or offer a standalone GET/SSE stream. Each request shares the
same account, browser, login flow and default store. Disconnecting a client does
not stop the server. After a replica restart, clients can initialize again without
depending on an old in-memory transport session.

`GET /healthz` returns 200 without opening Chrome or checking whether K-Ruoka is
signed in. Use it for process readiness/liveness, not account authentication.

| Option | Environment variable | Default |
| --- | --- | --- |
| `--transport` | `K_RUOKA_TRANSPORT` | `stdio` |
| `--http-host` | `K_RUOKA_HTTP_HOST` | `127.0.0.1` |
| `--http-port` | `K_RUOKA_HTTP_PORT` | `8080` |
| `--allowed-host` (repeatable) | `K_RUOKA_ALLOWED_HOSTS` (comma-separated) | SDK loopback hosts |
| `--allowed-origin` (repeatable) | `K_RUOKA_ALLOWED_ORIGINS` (comma-separated) | Reject every present Origin |

The Docker image runs `serve` by default, so setting `K_RUOKA_TRANSPORT=streamable-http`
and `K_RUOKA_HTTP_HOST=0.0.0.0` enables HTTP without overriding its command.

Run the listener behind an authenticating HTTPS proxy for remote access. The proxy
must authorize each MCP request. All callers share one browser profile and account.
Keep the browser login port private. For the proposed Azure deployment and its
open validation questions, see [issue #51](https://github.com/nikosavola/k-ruoka-mcp/issues/51).

## Tools

| Tool | What it does |
|---|---|
| `search_stores(query, limit?)` | Finds a store and its `store_id`. |
| `set_default_store(store_id)` | Saves the store to use when a call leaves out `store_id`. It is kept across restarts. |
| `search_products(queries, store_id?, use_history?, include_personal_offers?, delivery_at?)` | Search up to eight Finnish queries. With `use_history=true`, count matching available EANs in up to five delivered orders for the store among the latest twelve orders. Retry only the queries listed in `unfinishedQueries`. |
| `compare_packages(query, reference_ean, grams?, millilitres?, from_cart?, store_id?, delivery_at?, include_personal_offers?)` | Compare the minimum whole packs needed for a weight, volume or one existing cart line. Pass exactly one of grams, millilitres or from_cart=true. Returns up to five cheaper alternatives from the first 50 results with matching category and ingredient ID. Check labels and dietary needs. Savings are catalogue estimates in cents, assuming Plussa eligibility. No cart changes. |
| `get_cart(store_id?, minimums?, include_personal_offers?, delivery_at?)` | Reads the cart and item IDs. Optional minimums preview the price without changing the cart. |
| `set_cart_item(quantity, ean?, item_id?, store_id?, unit?, local_store_id?, allow_substitutes?)` | Set an exact total by EAN or cart item ID. Only an item ID accepts zero for removal. Only EAN writes accept local_store_id and allow_substitutes. |
| `ensure_cart_items(items, store_id?)` | Ensure minimum totals for up to six distinct EANs in the signed-in cart. Each item takes `ean` and an integer `quantity` in pieces. The server checks availability and rejects store-local and weight-priced products before writing. New items have substitutions disabled. Check `unverifiedEans` and `stoppedReason` for partial changes. |
| `clear_cart(store_id?)` | Empties the cart. You can't undo this. |
| `get_store_offers(store_id?, category?, offset?, min_percent?, delivery_at?)` | Browse featured online deals and get category slugs. Pass a slug to browse that category. Each page ranks up to 12 promotions by percent saved and shows one eligible product per deal. Follow nextOffset for more. Check unresolvedGroups for missing details. Prices in cents cover the full bundle. Use get_personal_offers for OmaPlussa. |
| `get_personal_offers(store_id?)` | Lists your OmaPlussa offers. |
| `list_shopping_lists(store_id?)` | Lists saved shopping lists (ostoslistat) with each `listId` and item count. |
| `get_shopping_list(list_id, store_id?)` | Reads a saved list without changing it or your cart. |
| `get_recurring_products(store_id?)` | Shows items ordered by the piece in at least three of the last five delivered orders for this store among the latest twelve orders. Typical quantity is the lower median. Check availability and the cart before reordering. Batch search with history and recurring products refresh the order list and can reuse details in memory for 15 minutes. |
| `list_orders(offset?, limit?)` | Lists your past web orders, newest first. |
| `get_order(order_id?)` | Shows one past order with its items, or the newest one. |
| `auth_status(store_id?)` | Tells whether the saved session is still signed in. |
| `start_login(port?)`, `login_status()`, `cancel_login()` | Sign in through the assistant. |

Pass `{"queries":[{"query":"6410405082657","details":true}]}` to read the declarations for an exact barcode. Look under `results[ean].details` for ingredient text, origin, nutrition per stated basis, labels such as `freeOfGluten`, `freeOfLactose` or `vegan`, and separate `contains`, `mayContain` and `freeFrom` lists. Missing declarations mean unknown. A lactose-free product may still contain milk.

Product search keeps the regular price. Set `include_personal_offers=true` to match OmaPlussa by EAN. A signed-out account can return an empty list. Set `delivery_at` to a future RFC3339 timestamp with an offset to check advertised validity. Prices are estimates. Plussa requires membership.

For example, search for `kahvi` with `offers_only=true` and `limit=50`. The limit counts matching products. Search scans up to three pages of 50 per term within the shared time budget. Check `scannedHits` and `offersExhaustive` before saying there are no other offers. Add `quantity=2` to keep offers that save money on exactly two packs. `bestDeal.totalCents` includes regular-priced leftovers and assumes one pack if quantity is omitted. Compare each EAN separately. Products with the same `personalOfferIndex` share a limit within a response.

To preview a recipe, pass `{"minimums":[{"ean":"6410405082657","quantity":2}],"include_personal_offers":true}` to `get_cart`. If one carton is in the cart, the preview adds one to the estimate. If there are three, it keeps all three. The signed-in cart and proposed items can contain up to 20 distinct fixed-price, non-local packaged products in total. The preview stops if the cart changes or a line cannot be priced.

`estimate.additionalCents` compares current and projected package costs at the same catalogue prices, excluding delivery and fees. The estimate uses at most one offer per barcode, shares redemption limits and assigns capped discounts to the most expensive eligible packs first. It assumes unused public campaign limits. A shared campaign ID and matching terms can qualify different products for a bundle. Check `assumesMixAndMatch` and confirm the actual price at checkout.

A cart belongs to a store, so the cart tools need a `store_id`. For example, `N137` is
K-Citymarket Helsinki Ruoholahti. A typical session finds a store with `search_stores`,
turns a product name into an EAN with `search_products`, then calls `set_cart_item`. To buy
something again, `get_order` gives each item's EAN, amount and unit in the form
`set_cart_item` takes.

Some of the tools behave in ways you might not expect.

- `set_cart_item` sets the quantity. It doesn't add to it. Calling it twice with
  `quantity: 1` leaves one item in the cart. We measured this on the live site.
- `item_id` is not an EAN. It exists only once the item is in the cart, so call
  `get_cart` first. K-Ruoka answers a wrong id with success and changes nothing, so the
  server checks the id and lists the valid ones.
- Check `isAvailable` in search results. A product can be in the catalogue but not for
  sale at that store, and `set_cart_item` still accepts its EAN.
- When given `item_id`, `set_cart_item` keeps the item's unit unless you pass one. The wrong unit turns
  2 kg into 2 pieces.
- The offers seen so far were already on the Plussa card, so adding an offer's product to
  the cart is enough to use it.
- A signed-out session still gets a cart. K-Ruoka returns an empty cart instead of an
  error. `get_cart` then shows `account: null`, and `auth_status` says you're signed out.
  Check this first if results look wrong.

Errors come back as normal tool results marked `isError`, with a message that tells the
model what to do next, such as running `login` again.

### Migration from 0.2 to 0.3

Refresh the tool list and update saved prompts before the first cart change. The new tools replace the old names without a compatibility switch.

- Use `search_products` for both single searches and `search_products_batch`. Pass `{"queries":[{"query":"kahvi"}]}` even for one term. Read the hits from `results.kahvi.results`.
- Replace `add_to_cart_batch` with `ensure_cart_items` for minimum quantities. Check `verifiedEans`, `unverifiedEans` and `stoppedReason` before retrying.
- Replace `add_to_cart`, `update_cart_item` and `remove_from_cart` with `set_cart_item`. Always supply the exact quantity. To remove an item, pass its `item_id` and zero.
- Use `compare_packages` to compare pack costs and `get_recurring_products` to find repeat purchases. Both leave the cart unchanged.

### Product search and cart changes

With MCP 2025-06-18 or later, read successful results from `structuredContent`. A short text block points there so proxies do not repeat the JSON. Older clients receive JSON as text. Errors still carry text. Arguments use snake_case and response fields use camelCase.

- `search_products` handles one to eight distinct Finnish queries. For example, `{"queries":[{"query":"jauheliha","limit":10},{"query":"tomaattimurska","quantity":2,"offers_only":true}]}`. The default limit is ten for a single term and five per term for multiple terms. The limits can total at most 50. Set `store_id`, `delivery_at`, `include_personal_offers` and `use_history` once for the whole call. Retry only `unfinishedQueries`.
- `set_cart_item` sets an exact `quantity`. Give an `ean` for a positive total or an `item_id` from `get_cart` to edit an existing line. The latter keeps its unit by default and accepts zero for removal. Only EAN writes accept `local_store_id` and `allow_substitutes`.

### Signing in through the assistant

`start_login` opens the browser and returns the same steps `login` prints. The steps
depend on the machine, so the assistant should pass them on as written. While a login
runs, the cart tools pause and say so, because one profile can have only one browser open.
`cancel_login` stops the login.

### Rate limit

The server waits at least 500 ms between requests to K-Ruoka. A model working through a
shopping list can send many calls at once, and the gap keeps that slower than a person
clicking. The first request goes out right away. `K_RUOKA_MIN_REQUEST_INTERVAL_MS` changes
the gap, and `0` turns it off.

## Configuration

| Variable | Default | Use |
|---|---|---|
| `K_RUOKA_CHROME` | Your platform's usual Chrome path | Path to Chrome |
| `K_RUOKA_PROFILE` | `k-ruoka-mcp/profile` in the platform data folder | Where the login is saved |
| `K_RUOKA_DEFAULT_STORE` | None | Default store until `set_default_store` saves one |
| `K_RUOKA_MIN_REQUEST_INTERVAL_MS` | `500` | Gap between requests, `0` turns it off |
| `K_RUOKA_IDLE_TIMEOUT_SECS` | Off | Closes the browser after this many idle seconds |
| `K_RUOKA_USER_AGENT` | Taken from Chrome | Overrides the User-Agent |
| `K_RUOKA_NO_XVFB` | Unset | Stops `login` from using `xvfb-run` |
| `K_RUOKA_TRACE_SHUTDOWN` | Unset | Prints startup and shutdown steps to stderr |
| `K_RUOKA_DEBUG_PORT` | `9222` | Docker only, the port the login relay watches |

## Caveats

- The private API isn't documented. We worked it out from the site's own code, and any
  K-Ruoka update can break it.
- We don't know how long a K-Plussa session lasts. Expect to run `login` again now and
  then.

## Terms of service

K-Ruoka's
[sopimusehdot](https://www.k-ruoka.fi/artikkelit/kayttoehdot/k-ruoka-fi-palvelun-sopimusehdot)
(15.6.2026) limit use of the service's material to

> Asiakkaan omaan henkilökohtaiseen yksityiseen käyttöön

which in English is roughly *the customer's own personal private use*. The account
holder is also responsible for everything done with their login, and Kesko can restrict
use or close an account at its own discretion.

This tool is built to stay within those terms. It uses one account, your own, and touches
only your own cart. No other user's data is read, nothing is collected in bulk, and
nothing is redistributed or sold. Requests are spaced out and far fewer than in normal
browsing. With no checkout, the tool can't place an order or spend money.

Read the current terms yourself and decide. They can change, and how they apply to an
assistant that acts for you on your own account is your call. Your K-Plussa account is
what's at risk. This is not legal advice.

## Trademarks

Not affiliated with or endorsed by Kesko Oyj. *K-Ruoka*, *K-Plussa*, *K-Citymarket*,
*Pirkka* and *Kesko* are trademarks of Kesko Oyj, used here only to say what this software
works with. No K-Ruoka content is redistributed. The project notes quote short parts of
API responses and of the site's public JavaScript only where that is the only way to
document the format.

Provided without warranty, see
[LICENSE](https://github.com/nikosavola/k-ruoka-mcp/blob/main/LICENSE).

## Development

See [CONTRIBUTING.md](https://github.com/nikosavola/k-ruoka-mcp/blob/main/CONTRIBUTING.md)
for the setup, the tests and how the server handles failures.

## Acknowledgements

- [mcp-ruoka](https://github.com/p18a/mcp-ruoka), an MCP server for searching Finnish
  grocery catalogues (K-Ruoka, S-kaupat, Alko).
- [chromiumoxide](https://github.com/mattsse/chromiumoxide), the CDP client that drives
  Chrome.
- [rmcp](https://github.com/modelcontextprotocol/rust-sdk), the official Rust MCP SDK.
- [maturin](https://github.com/PyO3/maturin), which packages the binary as a wheel so
  `uvx k-ruoka-mcp` works.
