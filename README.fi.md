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

MCP-palvelin, jonka avulla tekoälyavustaja hoitaa oman
[K-Ruoka](https://www.k-ruoka.fi)-tilisi ostoskoria. Se voi hakea tuotteita, lukea korin,
lisätä ja poistaa tuotteita, muuttaa määriä ja näyttää tallennetut ostoslistat sekä
aiemmat tilaukset.

Kassatoimintoa ei ole. Palvelin ei voi tehdä tilausta eikä käyttää rahaa.

> [!IMPORTANT]
> Käytä vain omalla tililläsi. K-Ruoan sopimusehdot sallivat palvelun vain *asiakkaan
> omaan henkilökohtaiseen yksityiseen käyttöön*, ja Kesko voi rajoittaa tai sulkea tilin
> oman harkintansa mukaan. Riski on sinun. Lue ensin [käyttöehdot](#käyttöehdot).

## Miten tämä toimii

K-Ruoalla ei ole julkista rajapintaa. Ostoskori on yksityisen rajapinnan takana, ja
rajapinta hyväksyy vain selaimen evästeet. Siksi palvelin ohjaa aitoa Chromea
DevTools-protokollalla, säilyttää selainprofiilin levyllä ja lähettää jokaisen kutsun
`fetch()`-kutsuna ladatun sivun sisältä. Selain liittää evästeet itse.

Sivusto on Cloudflaren takana. Läpi pääsee, kunhan User-Agentissa ei ole sanaa
`HeadlessChrome`.

```mermaid
flowchart LR
    A[Tekoälyavustaja<br>MCP-asiakas] <-->|JSON-RPC| B(k-ruoka-mcp)

    subgraph Selainkonteksti
        B <-->|CDP WebSocket| C[Google Chrome]
        D[(Profiili ja evästeet)] -.->|Tunnistautuminen| C
    end

    C <-->|"fetch() sivun sisältä"| E[K-Ruoka API<br>Cloudflare]
```

## Asennus

Tarvitset Google Chromen. Palvelin etsii sitä alustan tavallisesta asennuspaikasta. Muun
polun voi antaa muuttujalla `K_RUOKA_CHROME`.

Helpoin tapa käyttää palvelinta on `uvx`, joka ei vaadi erillistä asennusta.
PyPI-paketissa on valmiiksi käännetty ohjelma eikä lainkaan Python-koodia, joten Rustia ei
tarvita. Palvelimen voi asentaa myös Cargolla.

```sh
cargo binstall k-ruoka-mcp   # valmis binääri
cargo install k-ruoka-mcp    # kääntää lähdekoodista, vaatii Rust 1.88:n tai uudemman
```

Jokaisessa [GitHub-julkaisussa](https://github.com/nikosavola/k-ruoka-mcp/releases) on
myös binäärit Linuxille, macOS:lle ja Windowsille sekä `SHA256SUMS`-tiedosto.

<details>
<summary>Docker</summary>

Docker-kuva on `ghcr.io/nikosavola/k-ruoka-mcp`. Pidä kirjautuminen nimetyssä taltiossa.
Muuten jokainen käynnistys alkaa uloskirjautuneena. Kirjaudu kerran:

```sh
docker run -it --rm \
  -v k-ruoka-profile:/home/k-ruoka/.local/share/k-ruoka-mcp \
  -p 127.0.0.1:9222:9222 \
  ghcr.io/nikosavola/k-ruoka-mcp login --port 9222
```

Kontissa ei ole näyttöä, joten `login` tulostaa ikkunan sijaan `ssh`-komennon ja
`chrome://inspect`-osoitteen. `ssh`-rivillä on kontin oma nimi. Vaihda tilalle
Docker-isäntä tai `localhost`, jos Docker on omalla koneellasi.

Rekisteröi sitten palvelin samalla taltiolla:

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

Julkaise debug-portti vain osoitteeseen `127.0.0.1`. Portissa ei ole salasanaa, joten kuka
tahansa, joka saa siihen yhteyden, voi ohjata selainta. Jos haluat avustajan kirjaavan
sinut sisään `start_login`-työkalulla, lisää yllä oleviin argumentteihin `-p
127.0.0.1:9222:9222`. Portin on oltava mukana alusta asti, koska käynnissä oleva kontti ei
voi julkaista uutta porttia.

`just docker-login` ja `just docker-serve` tekevät saman paikallisesti käännetyllä kuvalla.

</details>

## Käyttöönotto

### 1. Kirjaudu sisään

Aja `uvx k-ruoka-mcp login`. Tai rekisteröi palvelin ensin ja pyydä avustajaa kirjaamaan
sinut sisään.

Selain avautuu k-ruoka.fi-sivulle. Valitse *Kirjaudu* ja kirjaudu sisään tavalliseen
tapaan. Palvelin huomaa kirjautumisen ja sulkee selaimen. Se ei koskaan kirjoita eikä näe
salasanaasi.

Selaimeen avautuu kaksi välilehteä. Käytä sitä, jonka otsikko on *Tuotteet | K-Ruoka
Verkkokauppa*. Toinen, jonka nimessä on `[k-ruoka-mcp] poller`, odottaa kirjautumista ja
lataa välillä muita sivuja.

Näytöttömällä koneella `login` tulostaa sen sijaan `ssh`-komennon ja
`chrome://inspect`-osoitteen. Niillä pääset selaimeen omalta koneeltasi. Linuxissa ilman
näyttöä `login` tarvitsee `xvfb-run`-ohjelman.

Kirjautuminen tallennetaan alustan datakansion alikansioon `k-ruoka-mcp/profile`,
Linuxissa esimerkiksi kansioon `~/.local/share/k-ruoka-mcp/profile`. Muuttuja
`K_RUOKA_PROFILE` siirtää sen muualle. **Käsittele tätä kansiota kuin salasanaa.** Aja
`login` uudelleen, kun istunto vanhenee.

### 2. Rekisteröi palvelin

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

Chrome käynnistyy vasta ensimmäisellä työkalukutsulla, joten palvelin ei kuormita konetta,
ennen kuin käytät sitä.

Etäasiakkaiden asetukset löytyvät [englanninkielisestä Streamable HTTP -ohjeesta](README.md#remote-clients-streamable-http).

## Työkalut

| Työkalu | Mitä se tekee |
|---|---|
| `search_stores(query, limit?)` | Etsii kaupan ja sen `store_id`-tunnuksen. |
| `set_default_store(store_id)` | Tallentaa kaupan, jota käytetään, kun kutsusta puuttuu `store_id`. Valinta säilyy, vaikka palvelin käynnistetään uudelleen. |
| `search_products(queries, store_id?, use_history?, include_personal_offers?, delivery_at?)` | Hakee enintään kahdeksalla hakusanalla. Valinnalla `use_history=true` laskee, monessako kaupan toimitetussa tilauksessa kukin saatavilla oleva tuote esiintyi. Haku kattaa enintään viisi tilausta tilin 12 viimeisimmästä tilauksesta. Yritä uudelleen vain hakuja, jotka on lueteltu kentässä `unfinishedQueries`. |
| `compare_packages(query, reference_ean, grams?, millilitres?, from_cart?, store_id?, delivery_at?, include_personal_offers?)` | Vertaa tarvittavien pakkausten hintoja. Anna määrä grammoina tai millilitroina tai käytä ostoskorin rivin määrää valinnalla from_cart=true. Saat 50 ensimmäisestä hakutuloksesta enintään viisi halvempaa vaihtoehtoa, joilla on sama tuoteryhmä ja raaka-ainetunnus. Tarkista tuotetiedot ja ruokavalioon sopivuus. Säästöarvio on sentteinä ja olettaa Plussa-jäsenyyden. Ostoskori ei muutu. |
| `get_cart(store_id?, minimums?, include_personal_offers?, delivery_at?)` | Näyttää ostoskorin ja tuotteiden tunnukset. Valinnalla `minimums` saat hinta-arvion muuttamatta koria. |
| `set_cart_item(quantity, ean?, item_id?, store_id?, unit?, local_store_id?, allow_substitutes?)` | Asettaa tarkan määrän EAN-koodilla tai koririvin tunnuksella. Nolla poistaa rivin vain, kun annat rivin tunnuksen. |
| `ensure_cart_items(items, store_id?)` | Täydentää kirjautuneen käyttäjän ostoskoria enintään kuudella tuotteella. Anna kullekin `ean` ja haluttu vähimmäiskappalemäärä `quantity`. Tarkista `unverifiedEans` ja `stoppedReason`. Palvelin tarkistaa saatavuuden ja hyväksyy vain kappaleittain myytäviä tuotteita, jotka eivät ole kauppakohtaisia. Uusille tuotteille ei sallita korvaavia tuotteita. |
| `clear_cart(store_id?)` | Tyhjentää korin. Tätä ei voi perua. |
| `get_store_offers(store_id?, category?, offset?, min_percent?, delivery_at?)` | Näyttää ajankohtaisia verkkokaupan tarjouksia ja tuoteryhmien tunnisteet. Valitse ryhmä tunnisteella. Haku järjestää enintään 12 tarjousta kerrallaan alennusprosentin mukaan ja näyttää yhden esimerkkituotteen kustakin tarjouksesta. Seuraavan sivun alku on nextOffset. Kenttä unresolvedGroups kertoo puuttuvien tuoteryhmätietojen määrän. Hinta on koko erän hinta sentteinä. Hae OmaPlussa-edut erikseen työkalulla get_personal_offers. |
| `get_personal_offers(store_id?)` | Listaa OmaPlussa-etusi. |
| `list_shopping_lists(store_id?)` | Näyttää tallennettujen ostoslistojen nimet, tunnisteet (`listId`) ja tuoterivien määrät. |
| `get_shopping_list(list_id, store_id?)` | Näyttää ostoslistan sisällön muuttamatta listaa tai ostoskoria. |
| `get_recurring_products(store_id?)` | Näyttää vähintään kolmessa tilauksessa kappaleittain ostetut tuotteet. Mukana on 12 uusimmasta tilauksesta enintään viisi tästä kaupasta toimitettua tilausta. Tyypillinen määrä on alempi mediaani. Tarkista saatavuus ja ostoskori ennen tilaamista. Tilauslista haetaan aina uudelleen. Tilaustietoja voidaan käyttää muistista 15 minuutin ajan. |
| `list_orders(offset?, limit?)` | Listaa aiemmat verkkotilauksesi uusimmasta alkaen. |
| `get_order(order_id?)` | Näyttää yhden aiemman tilauksen tuotteineen tai uusimman tilauksen. |
| `auth_status(store_id?)` | Kertoo, onko tallennettu istunto yhä kirjautunut. |
| `start_login(port?)`, `login_status()`, `cancel_login()` | Kirjautuminen avustajan kautta. |

Tuotehaku näyttää normaalihinnan. Valinta `include_personal_offers=true` yhdistää OmaPlussa-edut tuotteisiin EAN-koodin perusteella. Ilman kirjautumista lista voi olla tyhjä. Anna tuleva toimitusaika kentässä `delivery_at` RFC3339-muodossa aikavyöhykkeineen. Hinnat ovat arvioita. Plussa-hinta edellyttää jäsenyyttä.

Hae tuotetiedot tarkalla EAN-koodilla, esimerkiksi `{"queries":[{"query":"6410405082657","details":true}]}`. Kentässä `results[ean].details` näkyvät ainesosat, alkuperä, ravintoarvot ja tuotemerkinnät. Allergeenit on jaettu kenttiin `contains`, `mayContain` ja `freeFrom`. Puuttuva tieto ei tarkoita, että tuote sopii tiettyyn ruokavalioon.

Hae esimerkiksi sanalla `kahvi` ja valinnoilla `offers_only=true` ja `limit=50`. Kenttä `scannedHits` kertoo tarkistettujen tuotteiden määrän. Valinnalla `quantity=2` näet tarjoukset, joilla säästät ostaessasi tasan kaksi pakettia. Kokonaishinta `bestDeal.totalCents` sisältää myös normaalihintaiset pakkaukset. Jos määrä puuttuu, oletus on yksi pakkaus. Vertaa tuotteita erikseen. Saman vastauksen tuotteilla, joiden `personalOfferIndex` on sama, on yhteinen käyttöraja. Haku käy läpi enintään kolme 50 tuotteen sivua hakusanaa kohden. Jos `offersExhaustive` on epätosi, tarjouksia voi olla lisää.

Voit arvioida ostosten lisähinnan antamalla `get_cart`-työkalulle esimerkiksi `{"minimums":[{"ean":"6410405082657","quantity":2}],"include_personal_offers":true}`. Jos korissa on jo yksi tölkki, arvioon lisätään yksi. Suurempaa määrää ei pienennetä. Kirjautuneen käyttäjän korissa ja ehdotuksessa voi olla yhteensä enintään 20 eri kiinteähintaista pakkaustuotetta. Kauppakohtaisia tuotteita ei tueta.

Kenttä `estimate.additionalCents` kertoo hintaeron sentteinä ilman toimituskuluja. Laskenta käyttää yhtä tarjousta tuotetta kohden ja huomioi yhteiset käyttörajat. Rajattu etu kohdistetaan ensin kalleimpiin pakkauksiin. Julkisten tarjousten käyttörajat oletetaan käyttämättömiksi. Jos `assumesMixAndMatch` on tosi, arvio olettaa, että saman kampanjan eri tuotteita voi yhdistellä. Tarkista lopullinen hinta kassalla.

Kori kuuluu kauppaan, joten korityökalut tarvitsevat `store_id`-tunnuksen. Esimerkiksi
`N137` on K-Citymarket Helsinki Ruoholahti. Tavallisesti avustaja etsii kaupan
`search_stores`-työkalulla, muuttaa tuotteen nimen EAN-koodiksi
`search_products`-työkalulla ja kutsuu sitten `set_cart_item`-työkalua. Kun haluat ostaa
jotain uudelleen, `get_order` antaa kunkin tuotteen EAN-koodin, määrän ja yksikön siinä
muodossa, jonka `set_cart_item` hyväksyy.

Osa työkaluista toimii yllättävästi.

- `set_cart_item` asettaa määrän. Se ei kasvata sitä. Kaksi kutsua arvolla
  `quantity: 1` jättää koriin yhden tuotteen. Tämä on varmistettu oikealla sivustolla.
- `item_id` ei ole EAN. Se syntyy vasta, kun tuote on korissa, joten kutsu ensin
  `get_cart`. K-Ruoka vastaa väärään tunnisteeseen onnistumisella eikä muuta mitään, joten
  palvelin tarkistaa tunnisteen ja kertoo kelvolliset.
- Tarkista hakutuloksista `isAvailable`. Tuote voi olla valikoimassa mutta ei myynnissä
  siinä kaupassa, ja `set_cart_item` hyväksyy sen EAN-koodin silti.
- Kun annat `item_id`-tunnuksen, `set_cart_item` pitää tuotteen yksikön, ellet anna uutta. Väärä yksikkö tekee
  2 kg:sta 2 kappaletta.
- Tähän mennessä nähdyt edut ovat olleet valmiiksi Plussa-kortilla, joten edun tuotteen
  lisääminen koriin riittää sen käyttämiseen.
- Uloskirjautunutkin istunto saa korin. K-Ruoka palauttaa virheen sijaan tyhjän korin.
  Silloin `get_cart` näyttää `account: null`, ja `auth_status` kertoo, ettet ole
  kirjautunut. Tarkista tämä ensin, jos tulokset näyttävät oudoilta.

Virheet palautetaan tavallisina työkalun tuloksina, joissa on `isError`-merkintä. Viesti
kertoo mallille, mitä tehdä seuraavaksi, esimerkiksi ajaa `login` uudelleen.

### Päivitys versiosta 0.2 versioon 0.3

Päivitä työkaluluettelo ja avustajan tallennetut ohjeet ennen ensimmäistä ostoskorin muutosta. Vanhat työkalunimet poistuvat käytöstä.

- Käytä yksittäisiin hakuihin ja `search_products_batch`-kutsujen tilalla työkalua `search_products`. Anna yhdellekin hakusanalle `{"queries":[{"query":"kahvi"}]}`. Hakutulokset löytyvät kentästä `results.kahvi.results`.
- Korvaa `add_to_cart_batch` työkalulla `ensure_cart_items`, kun haluat varmistaa vähimmäismäärät. Tarkista `verifiedEans`, `unverifiedEans` ja `stoppedReason` ennen uutta yritystä.
- Korvaa `add_to_cart`, `update_cart_item` ja `remove_from_cart` työkalulla `set_cart_item`. Anna aina tarkka kokonaismäärä. Poista tuote antamalla sen `item_id` ja määräksi nolla.
- Vertaile pakkausten hintoja työkalulla `compare_packages` ja etsi usein ostettuja tuotteita työkalulla `get_recurring_products`. Kumpikaan ei muuta ostoskoria.

### Tuotehaku ja ostoskorin muutokset

MCP-versiosta 2025-06-18 alkaen onnistuneen kutsun tulos luetaan `structuredContent`-kentästä. Lyhyt tekstiviite estää välityspalvelinta toistamasta JSON-tulosta. Vanhemmat versiot saavat JSON-tuloksen tekstinä. Virheet palautetaan tekstinä. Parametrien nimet ovat muotoa snake_case ja tulosten kentät muotoa camelCase.

- `search_products` hyväksyy yhdestä kahdeksaan eri hakua, esimerkiksi `{"queries":[{"query":"jauheliha"},{"query":"tomaattimurska","quantity":2,"offers_only":true}]}`. Hakujen tulosrajat saavat olla yhteensä enintään 50. Toista vain kentässä `unfinishedQueries` mainitut haut.
- `set_cart_item` asettaa tarkan määrän. Anna joko `ean` ja positiivinen määrä tai koririvin `item_id` ja uusi määrä. Jälkimmäinen säilyttää yksikön oletuksena. Nolla poistaa rivin.

### Kirjautuminen avustajan kautta

`start_login` avaa selaimen ja palauttaa samat ohjeet, jotka `login` tulostaa. Ohjeet
riippuvat koneesta, joten avustajan kannattaa välittää ne sellaisinaan. Kirjautumisen
aikana korityökalut ovat tauolla ja kertovat sen, koska yhdellä profiililla voi olla auki
vain yksi selain. `cancel_login` keskeyttää kirjautumisen.

### Pyyntöjen tahti

Palvelin odottaa vähintään 500 ms K-Ruoalle lähetettävien pyyntöjen välillä. Ostoslistaa
läpi käyvä malli voi lähettää monta kutsua kerralla, ja tauko pitää tahdin hitaampana kuin
ihmisen klikkailu. Ensimmäinen pyyntö lähtee heti. `K_RUOKA_MIN_REQUEST_INTERVAL_MS`
muuttaa taukoa, ja `0` poistaa sen.

## Asetukset

| Muuttuja | Oletus | Käyttö |
|---|---|---|
| `K_RUOKA_CHROME` | Alustan tavallinen Chrome-polku | Chromen polku |
| `K_RUOKA_PROFILE` | `k-ruoka-mcp/profile` alustan datakansiossa | Kirjautumisen tallennuspaikka |
| `K_RUOKA_DEFAULT_STORE` | Ei mitään | Oletuskauppa, kunnes `set_default_store` tallentaa oman |
| `K_RUOKA_MIN_REQUEST_INTERVAL_MS` | `500` | Pyyntöjen väli, `0` poistaa sen |
| `K_RUOKA_IDLE_TIMEOUT_SECS` | Pois | Sulkee selaimen, kun se on ollut näin monta sekuntia käyttämättä |
| `K_RUOKA_USER_AGENT` | Chromesta | Korvaa User-Agentin |
| `K_RUOKA_NO_XVFB` | Ei asetettu | Estää `login`-komentoa käyttämästä `xvfb-run`-ohjelmaa |
| `K_RUOKA_TRACE_SHUTDOWN` | Ei asetettu | Tulostaa käynnistyksen ja sammutuksen vaiheet stderr-virtaan |
| `K_RUOKA_DEBUG_PORT` | `9222` | Vain Dockerissa. Portti, jota kirjautumisen välitin seuraa |

## Rajoitukset

- Yksityistä rajapintaa ei ole dokumentoitu. Se on selvitetty sivuston omasta koodista,
  ja mikä tahansa K-Ruoan päivitys voi rikkoa sen.
- K-Plussa-istunnon kestoa ei tiedetä. Varaudu ajamaan `login` aina välillä uudelleen.

## Käyttöehdot

K-Ruoan
[sopimusehdot](https://www.k-ruoka.fi/artikkelit/kayttoehdot/k-ruoka-fi-palvelun-sopimusehdot)
(15.6.2026) rajaavat palvelun aineiston käytön

> Asiakkaan omaan henkilökohtaiseen yksityiseen käyttöön

Tilinhaltija vastaa myös kaikesta, mitä hänen tunnuksillaan tehdään, ja Kesko voi
rajoittaa käyttöä tai sulkea tilin oman harkintansa mukaan.

Työkalu on tehty noudattamaan näitä ehtoja. Se käyttää yhtä tiliä, omaasi, ja koskee vain
omaan koriisi. Muiden käyttäjien tietoja ei lueta, mitään ei kerätä massana, eikä mitään
jaeta tai myydä eteenpäin. Pyynnöt lähetetään väljästi, ja niitä on paljon vähemmän kuin
tavallisessa selailussa. Kassatoimintoa ei ole, joten työkalu ei voi tehdä tilausta eikä
käyttää rahaa.

Lue voimassa olevat ehdot itse ja päätä. Ehdot voivat muuttua, ja se, miten ne koskevat
avustajaa, joka toimii puolestasi omalla tililläsi, on sinun arvioitavasi. Riskinä on oma
K-Plussa-tilisi. Tämä ei ole oikeudellista neuvontaa.

## Tavaramerkit

Projekti ei liity Kesko Oyj:hin, eikä Kesko ole hyväksynyt sitä. *K-Ruoka*, *K-Plussa*,
*K-Citymarket*, *Pirkka* ja *Kesko* ovat Kesko Oyj:n tavaramerkkejä, ja niitä käytetään
vain kertomaan, minkä kanssa ohjelma toimii. K-Ruoan sisältöä ei jaeta eteenpäin.
Projektin muistiinpanot lainaavat lyhyitä otteita rajapinnan vastauksista ja sivuston
julkisesta JavaScriptistä vain silloin, kun muotoa ei voi muuten kuvata.

Ei takuuta, katso [LICENSE](https://github.com/nikosavola/k-ruoka-mcp/blob/main/LICENSE).

## Kehittäminen

Asennus, testit ja virheiden käsittely on kuvattu tiedostossa
[CONTRIBUTING.md](https://github.com/nikosavola/k-ruoka-mcp/blob/main/CONTRIBUTING.md)
(englanniksi).

## Kiitokset

- [mcp-ruoka](https://github.com/p18a/mcp-ruoka), MCP-palvelin suomalaisten
  ruokakauppojen valikoimien hakuun (K-Ruoka, S-kaupat, Alko).
- [chromiumoxide](https://github.com/mattsse/chromiumoxide), CDP-asiakas, joka ohjaa
  Chromea.
- [rmcp](https://github.com/modelcontextprotocol/rust-sdk), virallinen Rustin MCP-SDK.
- [maturin](https://github.com/PyO3/maturin), joka paketoi binäärin wheel-paketiksi, jotta
  `uvx k-ruoka-mcp` toimii.
