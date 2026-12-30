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


En MCP-server som låter en AI-assistent sköta varukorgen på ditt eget
[K-Ruoka](https://www.k-ruoka.fi)-konto. Den kan söka varor, läsa korgen, lägga till och
ta bort varor, ändra antal och visa sparade inköpslistor och tidigare beställningar.

Den har ingen kassa. Ingenting här kan lägga en beställning eller spendera pengar.

> [!IMPORTANT]
> Använd den bara med ditt eget konto. K-Ruokas villkor tillåter tjänsten bara för
> *kundens eget personliga privata bruk*, och Kesko kan begränsa eller stänga ett konto
> efter eget gottfinnande. Risken är din. Läs avsnittet om
> [användarvillkor](#användarvillkor) först.

## Så fungerar det

K-Ruoka har inget offentligt API. Varukorgen ligger bakom ett privat API som bara godtar
webbläsarens kakor. Därför styr servern en riktig Chrome via DevTools-protokollet, sparar
en webbläsarprofil på disk och skickar varje anrop som ett `fetch()` inifrån den laddade
sidan. Webbläsaren lägger till kakorna själv.

Sajten ligger bakom Cloudflare. För att komma igenom räcker det att User-Agent inte
innehåller ordet `HeadlessChrome`.

```mermaid
flowchart LR
    A[AI-assistent<br>MCP-klient] <-->|JSON-RPC| B(k-ruoka-mcp)

    subgraph Webbläsarkontext
        B <-->|CDP WebSocket| C[Google Chrome]
        D[(Profil & kakor)] -.->|Autentisering| C
    end

    C <-->|"fetch() inifrån sidan"| E[K-Ruoka API<br>Cloudflare]
```

## Installation

Du behöver Google Chrome. Servern letar efter den där din plattform brukar installera
den, och `K_RUOKA_CHROME` pekar ut en annan sökväg.

Det enklaste sättet att köra servern är `uvx`, som inte kräver någon separat installation.
PyPI-paketet innehåller en färdig binär och ingen Python-kod, så du behöver inte Rust. Du
kan också installera den med cargo.

```sh
cargo binstall k-ruoka-mcp   # färdig binär
cargo install k-ruoka-mcp    # bygger från källkod, kräver Rust 1.88 eller senare
```

Varje [GitHub-release](https://github.com/nikosavola/k-ruoka-mcp/releases) har också
binärerna för Linux, macOS och Windows, med en `SHA256SUMS`-fil.

<details>
<summary>Docker</summary>

Avbildningen är `ghcr.io/nikosavola/k-ruoka-mcp`. Spara inloggningen i en namngiven volym,
annars börjar varje körning utloggad. Logga in en gång:

```sh
docker run -it --rm \
  -v k-ruoka-profile:/home/k-ruoka/.local/share/k-ruoka-mcp \
  -p 127.0.0.1:9222:9222 \
  ghcr.io/nikosavola/k-ruoka-mcp login --port 9222
```

En container har ingen skärm, så `login` skriver ut ett `ssh`-kommando och en
`chrome://inspect`-adress i stället för att öppna ett fönster. `ssh`-raden innehåller
containerns eget värdnamn. Byt ut det mot Docker-värden, eller mot `localhost` om Docker
körs på din egen dator.

Registrera sedan servern med samma volym:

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

Publicera debugporten bara på `127.0.0.1`. Porten har inget lösenord, så alla som når den
kan styra webbläsaren. Om assistenten ska kunna logga in dig med `start_login`, lägg till
`-p 127.0.0.1:9222:9222` i argumenten ovan. Den måste finnas med från start, eftersom en
container som redan körs inte kan publicera en ny port.

`just docker-login` och `just docker-serve` gör samma sak med en lokalt byggd avbildning.

</details>

## Kom igång

### 1. Logga in

Kör `uvx k-ruoka-mcp login`. Eller registrera servern först och be din assistent logga in
dig.

En webbläsare öppnas på k-ruoka.fi. Klicka på *Kirjaudu* och logga in som vanligt.
Servern märker inloggningen och stänger webbläsaren. Den skriver aldrig in och ser aldrig
ditt lösenord.

Två flikar öppnas. Använd den som heter *Tuotteet | K-Ruoka Verkkokauppa*. Den andra,
märkt `[k-ruoka-mcp] poller`, väntar på inloggningen och laddar andra sidor då och då.

På en dator utan skärm skriver `login` i stället ut ett `ssh`-kommando och en
`chrome://inspect`-adress. Med dem når du webbläsaren från din egen dator. På Linux utan
skärm behöver `login` programmet `xvfb-run`.

Inloggningen sparas i mappen `k-ruoka-mcp/profile` i plattformens datamapp, till exempel
under `~/.local/share` på Linux. `K_RUOKA_PROFILE` flyttar den. **Behandla mappen som ett
lösenord.** Kör `login` igen när sessionen går ut.

### 2. Registrera servern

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

Chrome startar först vid det första verktygsanropet, så servern kostar ingenting förrän du
använder den.

För fjärrklienter, se [Streamable HTTP i den engelska guiden](README.md#remote-clients-streamable-http).

## Verktyg

| Verktyg | Vad det gör |
|---|---|
| `search_stores(query, limit?)` | Hittar en butik och dess `store_id`. |
| `set_default_store(store_id)` | Sparar butiken som används när ett anrop saknar `store_id`. Den finns kvar efter omstart. |
| `search_products(queries, store_id?, use_history?, include_personal_offers?, delivery_at?)` | Söker med upp till åtta finska sökord. Med `use_history=true` visas hur ofta varorna ingick i upp till fem levererade beställningar från butiken bland kontots tolv senaste beställningar. Upprepa bara sökningarna i `unfinishedQueries`. |
| `compare_packages(query, reference_ean, grams?, millilitres?, from_cart?, store_id?, delivery_at?, include_personal_offers?)` | Jämför priset för hela förpackningar. Ange gram, milliliter eller from_cart=true för mängden på en rad i varukorgen. Visar högst fem billigare alternativ med samma kategori och ingrediens-ID bland de första 50 träffarna. Kontrollera innehåll och kostkrav. Besparingen anges i cent och förutsätter Plussa-medlemskap. Varukorgen ändras inte. |
| `get_cart(store_id?, minimums?, include_personal_offers?, delivery_at?)` | Visar varukorgen och varornas id. Med `minimums` kan du uppskatta priset utan att ändra varukorgen. |
| `set_cart_item(quantity, ean?, item_id?, store_id?, unit?, local_store_id?, allow_substitutes?)` | Anger exakt mängd via EAN eller varukorgens rad-ID. Noll tar bort raden om du anger radens ID. |
| `ensure_cart_items(items, store_id?)` | Fyller på den inloggade kundens varukorg med upp till sex varor. Ange `ean` och önskat minsta antal `quantity` per vara. Kontrollera `unverifiedEans` och `stoppedReason`. Servern kontrollerar tillgängligheten och godtar bara styckevaror som inte är butiksspecifika. Nya varor får inte ersättas. |
| `clear_cart(store_id?)` | Tömmer korgen. Det går inte att ångra. |
| `get_store_offers(store_id?, category?, offset?, min_percent?, delivery_at?)` | Visar utvalda erbjudanden på nätet och kategoriernas koder. Välj en kategori med dess kod. Varje sida visar upp till 12 erbjudanden i ordning efter rabattprocent och en exempelprodukt per erbjudande. Fortsätt med nextOffset. Fältet unresolvedGroups anger hur många grupper som saknar uppgifter. Priset gäller hela paketet i cent. Hämta personliga erbjudanden med get_personal_offers. |
| `get_personal_offers(store_id?)` | Visar dina OmaPlussa-förmåner. |
| `list_shopping_lists(store_id?)` | Visar sparade inköpslistor med `listId` och antal rader. |
| `get_shopping_list(list_id, store_id?)` | Visar en inköpslista utan att ändra listan eller varukorgen. |
| `get_recurring_products(store_id?)` | Visar styckevaror som köpts i minst tre beställningar. Av de tolv senaste beställningarna används upp till fem levererade från butiken. Typiskt antal är den lägre medianen. Kontrollera tillgänglighet och varukorg före köp. Listan hämtas alltid på nytt. Orderuppgifter kan återanvändas ur minnet i 15 minuter. |
| `list_orders(offset?, limit?)` | Visar dina tidigare webbeställningar, nyaste först. |
| `get_order(order_id?)` | Visar en tidigare beställning med varor, eller den senaste. |
| `auth_status(store_id?)` | Visar om den sparade sessionen fortfarande är inloggad. |
| `start_login(port?)`, `login_status()`, `cancel_login()` | Inloggning via assistenten. |

Produktsökningen visar ordinarie pris. Ange `include_personal_offers=true` för att matcha OmaPlussa-erbjudanden med EAN-koder. Listan kan vara tom om du är utloggad. Ange en framtida leveranstid i `delivery_at` i RFC3339-format med tidszon. Priserna är uppskattningar. Plussa-priser kräver medlemskap.

Ange en exakt EAN-kod, till exempel `{"queries":[{"query":"6410405082657","details":true}]}`. I `results[ean].details` finns ingredienser, ursprung, näringsvärden och märkningar. Allergener redovisas separat i `contains`, `mayContain` och `freeFrom`. Saknade uppgifter betyder att det är okänt om produkten passar en viss kost.

Sök till exempel på `kahvi` med `offers_only=true` och `limit=50`. Fältet `scannedHits` visar hur många produkter som kontrollerades. Ange `quantity=2` för att se erbjudanden som ger rabatt på exakt två paket. Totalpriset `bestDeal.totalCents` omfattar även paket till ordinarie pris. Om mängden saknas räknar vi med ett paket. Jämför varje produkt för sig. Produkter med samma `personalOfferIndex` i ett svar delar på samma gräns. Sökningen går igenom högst tre sidor med 50 produkter per sökord. Om `offersExhaustive` är falskt kan det finnas fler erbjudanden.

För att uppskatta merkostnaden kan du ange `{"minimums":[{"ean":"6410405082657","quantity":2}],"include_personal_offers":true}` i `get_cart`. Om det redan finns en förpackning i korgen räknas en till med. Större mängder lämnas orörda. Den inloggade kundens korg och förslaget får tillsammans omfatta högst 20 olika förpackade varor med fast pris. Butiksspecifika varor stöds inte.

Fältet `estimate.additionalCents` visar prisskillnaden i cent utan leveransavgifter. Beräkningen använder ett erbjudande per streckkod och tar hänsyn till gemensamma köpgränser. Begränsade förmåner tilldelas de dyraste förpackningarna först. För allmänna kampanjer antas hela kvoten finnas kvar. Om `assumesMixAndMatch` är sant bygger priset på att olika varor i samma kampanj kan kombineras. Kontrollera priset i kassan.

En korg hör till en butik, så korgverktygen behöver ett `store_id`. Till exempel är `N137`
K-Citymarket Helsinki Ruoholahti. Oftast hittar assistenten en butik med `search_stores`,
gör om ett varunamn till en EAN-kod med `search_products` och anropar sedan
`set_cart_item`. För att köpa något igen ger `get_order` varje varas EAN-kod, antal och
enhet i den form som `set_cart_item` tar.

En del av verktygen beter sig på sätt du kanske inte väntar dig.

- `set_cart_item` sätter antalet. Den lägger inte till. Två anrop med `quantity: 1`
  ger en vara i korgen. Det är uppmätt på den riktiga sajten.
- `item_id` är ingen EAN-kod. Den finns först när varan ligger i korgen, så anropa
  `get_cart` först. K-Ruoka svarar på ett felaktigt id med ett lyckat svar och ändrar
  ingenting, så servern kontrollerar id:t och listar de giltiga.
- Kontrollera `isAvailable` i sökresultaten. En vara kan finnas i sortimentet men inte
  säljas i den butiken, och `set_cart_item` godtar ändå dess EAN-kod.
- Med `item_id` behåller `set_cart_item` varans enhet om du inte anger en ny. Fel enhet gör
  2 kg till 2 styck.
- De förmåner vi sett hittills låg redan på Plussa-kortet, så det räcker att lägga
  förmånens vara i korgen för att använda den.
- En utloggad session får också en korg. K-Ruoka returnerar en tom korg i stället för
  ett fel. Då visar `get_cart` `account: null`, och `auth_status` säger att du är utloggad.
  Kontrollera det först om resultaten ser konstiga ut.

Fel kommer tillbaka som vanliga verktygsresultat märkta med `isError`, med ett
meddelande som säger åt modellen vad den ska göra härnäst, till exempel köra `login` igen.

### Uppgradering från 0.2 till 0.3

Uppdatera verktygslistan och assistentens sparade instruktioner före den första ändringen i varukorgen. De gamla verktygsnamnen försvinner.

- Använd `search_products` för enskilda sökningar och i stället för `search_products_batch`. Ange `{"queries":[{"query":"kahvi"}]}` även för ett enda sökord. Träffarna finns i `results.kahvi.results`.
- Ersätt `add_to_cart_batch` med `ensure_cart_items` för att ange minsta antal. Kontrollera `verifiedEans`, `unverifiedEans` och `stoppedReason` före ett nytt försök.
- Ersätt `add_to_cart`, `update_cart_item` och `remove_from_cart` med `set_cart_item`. Ange alltid den exakta mängden. Ta bort en vara genom att ange dess `item_id` och mängden noll.
- Jämför förpackningspriser med `compare_packages` och hitta återkommande köp med `get_recurring_products`. Båda lämnar varukorgen oförändrad.

### Produktsökning och ändringar i varukorgen

Från och med MCP-version 2025-06-18 finns resultatet av ett lyckat anrop i `structuredContent`. En kort texthänvisning hindrar proxyservern från att upprepa JSON-svaret. Äldre versioner får JSON som text. Fel skickas som text. Parametrarna använder snake_case och svarsfälten camelCase.

- `search_products` tar en till åtta olika sökningar på finska, till exempel `{"queries":[{"query":"jauheliha"},{"query":"tomaattimurska","quantity":2,"offers_only":true}]}`. Summan av sökningarnas resultatgränser får vara högst 50. Upprepa bara sökningarna i `unfinishedQueries`.
- `set_cart_item` anger exakt mängd. Ange antingen `ean` med en positiv mängd eller en befintlig rads `item_id` med en ny mängd. I det senare fallet behålls enheten som standard. Noll tar bort raden.

### Inloggning via assistenten

`start_login` öppnar webbläsaren och returnerar samma steg som `login` skriver ut. Stegen
beror på datorn, så assistenten bör återge dem som de är. Medan en inloggning pågår är
korgverktygen pausade och säger det, eftersom en profil bara kan ha en webbläsare öppen.
`cancel_login` avbryter inloggningen.

### Anropstakt

Servern väntar minst 500 ms mellan anropen till K-Ruoka. En modell som går igenom en
inköpslista kan skicka många anrop på en gång, och pausen gör takten långsammare än när en
människa klickar. Det första anropet går iväg direkt. `K_RUOKA_MIN_REQUEST_INTERVAL_MS`
ändrar pausen, och `0` stänger av den.

## Inställningar

| Variabel | Standard | Användning |
|---|---|---|
| `K_RUOKA_CHROME` | Plattformens vanliga Chrome-sökväg | Sökväg till Chrome |
| `K_RUOKA_PROFILE` | `k-ruoka-mcp/profile` i plattformens datamapp | Var inloggningen sparas |
| `K_RUOKA_DEFAULT_STORE` | Ingen | Standardbutik tills `set_default_store` sparar en |
| `K_RUOKA_MIN_REQUEST_INTERVAL_MS` | `500` | Paus mellan anrop, `0` stänger av den |
| `K_RUOKA_IDLE_TIMEOUT_SECS` | Av | Stänger webbläsaren efter så många sekunder utan användning |
| `K_RUOKA_USER_AGENT` | Från Chrome | Ersätter User-Agent |
| `K_RUOKA_NO_XVFB` | Inte satt | Hindrar `login` från att använda `xvfb-run` |
| `K_RUOKA_TRACE_SHUTDOWN` | Inte satt | Skriver start- och avstängningsstegen till stderr |
| `K_RUOKA_DEBUG_PORT` | `9222` | Bara Docker, porten som inloggningsreläet bevakar |

## Begränsningar

- Det privata API:et är inte dokumenterat. Vi har tagit reda på det från sajtens egen kod,
  och vilken K-Ruoka-uppdatering som helst kan få det att sluta fungera.
- Vi vet inte hur länge en K-Plussa-session varar. Räkna med att köra `login` igen ibland.

## Användarvillkor

K-Ruokas
[avtalsvillkor](https://www.k-ruoka.fi/artikkelit/kayttoehdot/k-ruoka-fi-palvelun-sopimusehdot)
(15.6.2026) begränsar användningen av tjänstens material till

> Asiakkaan omaan henkilökohtaiseen yksityiseen käyttöön

som på svenska ungefär betyder *kundens eget personliga privata bruk*. Kontohavaren
ansvarar också för allt som görs med hens inloggning, och Kesko kan begränsa användningen
eller stänga ett konto efter eget gottfinnande.

Verktyget är byggt för att hålla sig inom villkoren. Det använder ett konto, ditt eget,
och rör bara din egen korg. Inga andra användares uppgifter läses, ingenting samlas in i
bulk, och ingenting delas vidare eller säljs. Anropen sprids ut och är långt färre än vid
vanlig surfning. Eftersom det inte finns någon kassa kan verktyget inte lägga en
beställning eller spendera pengar.

Läs de gällande villkoren själv och bestäm. De kan ändras, och hur de gäller för en
assistent som agerar åt dig på ditt eget konto är ditt beslut. Det är ditt K-Plussa-konto
som står på spel. Detta är inte juridisk rådgivning.

## Varumärken

Inte kopplat till eller godkänt av Kesko Oyj. *K-Ruoka*, *K-Plussa*, *K-Citymarket*,
*Pirkka* och *Kesko* är varumärken som tillhör Kesko Oyj och används här bara för att
säga vad programmet fungerar med. Inget K-Ruoka-innehåll sprids vidare. Projektets
anteckningar citerar korta delar av API-svar och av sajtens publika JavaScript bara där
det är enda sättet att beskriva formatet.

Utan garanti, se [LICENSE](https://github.com/nikosavola/k-ruoka-mcp/blob/main/LICENSE).

## Utveckling

Se [CONTRIBUTING.md](https://github.com/nikosavola/k-ruoka-mcp/blob/main/CONTRIBUTING.md)
(på engelska) för installation, tester och hur servern hanterar fel.

## Tack till

- [mcp-ruoka](https://github.com/p18a/mcp-ruoka), en MCP-server för att söka i finska
  matbutikers sortiment (K-Ruoka, S-kaupat, Alko).
- [chromiumoxide](https://github.com/mattsse/chromiumoxide), CDP-klienten som styr Chrome.
- [rmcp](https://github.com/modelcontextprotocol/rust-sdk), den officiella MCP-SDK:n för
  Rust.
- [maturin](https://github.com/PyO3/maturin), som paketerar binären som ett wheel så att
  `uvx k-ruoka-mcp` fungerar.
