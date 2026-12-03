# Analisi del progetto News Aggregator

Data: 2 dicembre 2026. Commit analizzato: `6fa7054` (`main`, v2.0.0, riscrittura in Rust). Sostituisce l'analisi del 19 novembre, che riguardava la versione Python non più presente nel repo (resta nella cronologia git).

Come leggere le etichette:

- **[ESEGUITO]**: riprodotto lanciando l'app, i test o un programma di prova.
- **[CODICE]**: verificato leggendo il codice, non eseguito.
- **[SOSPETTO]**: ipotesi plausibile, non verificata.

Le prove sono state fatte su un clone in una cartella temporanea, con percorsi XDG isolati. Dati utente e log reali sono stati solo letti. L'unico file modificato nel progetto è questo.

---

## Stato al 2 dicembre 2026

Le fasi 1-7 sono state eseguite nel branch `audit/2026-12-02`; i punti qui sotto descrivono il codice **prima** delle correzioni. Scelte e parti non fatte:

- **M2**: i link aperti restano senza parametri di tracking noti (`utm_*`, `fbclid`…); tutto il resto, frammento compreso, è conservato.
- **M9**: le favicon SVG e WebP non sono più scaricate. Un sito che offre solo quelle mostra l'icona generica.
- **B10**: i pulsanti restano tra 0,75 e 1,5. Da v2.1.0 righe, riquadri e sidebar crescono con il testo scelto e a 1,5 si legge tutto (3 dicembre, provato a 900, 1280 e 1920 px).
- **Feed con candidato principale sempre in errore**: da v2.1.0 il feed di riserva trovato resta in memoria per un'ora, senza rifare la ricerca a ogni aggiornamento. «Aggiorna» sul singolo feed riprova subito quello principale.
- **B15 / fase 8**: aggiornati reqwest 0.13, le dipendenze compatibili e iced 0.14, insieme a `rust-suite-common` (3 dicembre, v2.1.1). resvg e image restano fermi.
- **Lentezza nel passare da una notizia all'altra** (3 dicembre, non trovata dall'analisi): a ogni clic il renderer ridisegnava per intero ombre e riquadri grandi quanto i pannelli, una volta per ciascuna delle 17-28 zone cambiate. Ora ombre e riquadri sono divisi in pezzi piccoli: da circa 400 ms a circa 8 ms per il primo fotogramma (1920×1052).

---

## Riassunto

1. Compila, passa fmt, clippy e tutti i 29 test, parte e si chiude bene. Memoria e CPU corrispondono al README. L'architettura a tre crate è sana: **va tenuta e sistemata, non riscritta**.
2. La riscrittura ha però introdotto **regressioni visibili nei tuoi dati**: Guru3D è muto (0 articoli su 20, senza errori) e 49 articoli salvati hanno come autore la parola "author".
3. Tre problemi gravi di robustezza: un `feeds.json` danneggiato viene **sovrascritto e perso** al primo feed aggiunto, due istanze aperte si cancellano i dati a vicenda, una favicon SVG malevola fa **crashare l'app a ogni avvio**.
4. Il workflow di release ha un controllo troppo largo: una PR da un fork con branch `main` può arrivare al job che pubblica. I test non toccano mai il client HTTP reale né la UI.
5. Le fasi 1-3 (circa 2 giorni) risolvono tutto ciò che è grave. Il resto è pulizia. Nessuna parte merita una riscrittura.

---

## 1. Cos'è e cosa funziona

Lettore RSS/Atom solo testo per Linux/KDE Wayland. Rust edition 2024, circa 8.550 righe di sorgente più 1.400 di test. `na-core` (dominio), `na-infra` (rete, file, tray), `na-ui` (iced 0.13, tiny-skia). Dipende da `rust-suite-common` bloccata a un commit. Si installa con `./install.sh`.

| Prova | Esito |
|---|---|
| `cargo fmt --check` | OK |
| `cargo clippy --all-targets -D warnings` | OK, zero avvisi |
| `cargo test --workspace --locked` | OK, 29 su 29 (20 core, 9 infra, **0 UI**) |
| `cargo build --release --locked` | OK, 2 min 35 s, binario 12,8 MB |
| Avvio in KWin virtuale isolato, 7 feed e 280 articoli | OK. PSS 34,6 MiB, 7 thread, 0 tick di CPU in 10 s a riposo |
| SIGTERM | OK, uscita 0 in 4 ms |
| `--bench-core` | 0,65 ms (README: 0,75 ms) |
| `cargo audit` | 0 vulnerabilità. 11 avvisi "unmaintained", 2 "unsound" (`lru`), tutti transitivi |
| `cargo machete` | 1 dipendenza inutilizzata |
| Segreti nella cronologia git (tutti i branch, ricerca per pattern) | Nessuno trovato |
| CI su GitHub | Verde |

Non verificati: `install.sh` (avrebbe sovrascritto la tua installazione), tray reale, memoria in tray, cold start, interazione con mouse e tastiera.

---

## 2. Problemi

### Gravità alta

**A1. Guru3D non mostra più articoli** [ESEGUITO]
`crates/na-core/src/feed_parser.rs:246` e `:257`
- Il feed dichiara il namespace `https://www.w3.org/2005/Atom` (con la `s`). `feed-rs` ignora tutto il contenuto e il codice lo considera "feed vuoto valido".
- Feed scaricato oggi: 20 `<entry>`, **0 articoli letti**. Cambiando solo il namespace in `http://` se ne leggono 20. Nel backup del 19 novembre (versione Python) gli articoli erano 20, nel file attuale sono 0.
- **Correzione:** normalizzare i namespace noti da `https` a `http` prima del parsing. Se il documento contiene `<entry>` o `<item>` ma il risultato è vuoto, restituire un errore visibile invece di un successo.

**A2. Un `feeds.json` danneggiato viene perso** [ESEGUITO]
`crates/na-infra/src/feed_manager.rs:186-218`
- Se il JSON non è leggibile si parte con un catalogo vuoto. Alla prima scrittura il file originale viene sostituito, senza copia.
- Prova: 5 feed, file troncato di 1 byte, aggiunta di un feed: resta **1 feed** e nessun backup. Lo stesso vale per le singole sorgenti o gli articoli scartati come non validi [CODICE]. In forma minore succede anche alle impostazioni (`settings_store.rs:43-79`): un solo campo non valido azzera tutto.
- **Correzione:** prima di ripartire da vuoto, rinominare il file in `feeds.json.corrupt-<data>` e avvisare in UI. Se il file esiste ma non si riesce a leggerlo, bloccare le scritture.

**A3. Nessun blocco di istanza singola** [ESEGUITO]
`crates/na-ui/src/main.rs:63`, `crates/na-infra/src/feed_manager.rs:220`
- La seconda istanza parte senza problemi. Due manager sullo stesso file: A aggiunge un feed, B ne aggiunge un altro, **quello di A sparisce**. È facile che capiti, perché con la finestra chiusa nel tray si rilancia l'app dal menu.
- **Correzione:** `suite_platform::FileLock` esiste già nella libreria comune e non è usato. Acquisirlo all'avvio. La seconda istanza dovrebbe riportare in primo piano la prima, oppure uscire con un messaggio.

**A4. Una favicon SVG malevola blocca l'app per sempre** [ESEGUITO]
`crates/na-ui/src/icons.rs:121-134`, `crates/na-infra/src/site_icon_service.rs:234-240`
- L'SVG scaricato da un sito viene letto nel thread della UI. Con 100.000 `<g>` annidati (meno di 1 MiB, quindi entro il limite) si ha stack overflow e abort. L'icona è già in cache: **due avvii su due crashano**. Tolto il file, l'app riparte.
- Un SVG con `feTurbulence numOctaves="1000000"` non finisce entro 30 s. Un PNG 20000×20000 da 389 KB occupa 405 MB e 30 s, sempre nel thread della UI.
- **Correzione:** non accettare SVG dalla rete (restano PNG, ICO, ecc.). Limitare le dimensioni dei raster con `image::io::Limits` (per esempio 1024×1024), decodificare fuori dal thread UI e salvare in cache solo icone già decodificate.

**A5. Il workflow di release può scattare da un fork** [CODICE]
`.github/workflows/release.yml:14-17`
- La condizione controlla `head_branch == 'main'` e il messaggio di commit, ma non l'evento né il repository di origine. Una PR da un fork con branch chiamato `main` e messaggio `[release] v9.9.9` soddisfa tutte le condizioni, con `contents: write`. Il repo è pubblico. GitHub chiede approvazione solo alla prima PR di un nuovo contributore, e `main` non è protetto.
- Non ho provato l'attacco completo: che GitHub accetti come target un commit del fork è [SOSPETTO].
- **Correzione:** aggiungere `github.event.workflow_run.event == 'push'` e `head_repository.full_name == github.repository`.

**A6. Link sbagliato negli articoli Atom** [ESEGUITO]
`crates/na-core/src/feed_parser.rs:276-280`
- Si prende il primo `<link>`, ignorando `rel`. Con un feed in stile Blogger si apre il feed dei commenti invece dell'articolo, con un allegato si apre l'mp3.
- **Correzione:** preferire `rel="alternate"` o `rel` assente. Escludere `self`, `edit`, `replies`, `enclosure`.

**A7. Un feed può congelare l'app: `strip_html` è quadratico** [ESEGUITO]
`crates/na-core/src/feed_parser.rs:15-104`
- Ogni `<a` senza chiusura fa rileggere tutto il resto del testo. In release: 50 KB 0,7 s, 100 KB 2,9 s, 200 KB 12,5 s, 400 KB **47,5 s**. Il limite di download è 10 MiB.
- Occupa uno dei 2 worker Tokio e non si può annullare: due feed così bloccano rete e timer.
- **Correzione:** se non c'è un `>` successivo, ricordarlo e non cercarlo più. Troncare inoltre il testo grezzo (per esempio a 64 KiB) prima di ripulirlo, dato che il sommario finale è di 800 caratteri.

### Gravità media

**M1. Autore sempre "author" nei feed RSS** [ESEGUITO]
`feed_parser.rs:302-306`. Per `<author>` RSS, `feed-rs` mette il valore in un altro campo e lascia `name = "author"`. Nel tuo `feeds.json`: 31 su 31 TechPowerUp News, 17 Tom's Hardware, 1 TechPowerUp Reviews. La UI mostra "Di author". **Correzione:** se `name == "author"`, usare il campo email estraendo il nome tra parentesi.

**M2. Articoli nuovi segnati come già letti** [ESEGUITO]
`models.rs:141-149` con `item_identity.rs:70-74`. Se il GUID è nuovo ma il link coincide, l'articolo eredita letto e data dal vecchio. I frammenti (`#v1`, `#v2`) vengono tolti, quindi changelog e pagine di stato collidono. Prova: un articolo nuovo risulta 0 nuovi, letto, vecchio di 30 ore. Senza GUID, due articoli con frammento diverso diventano uno solo. Difetto ereditato da Python. **Correzione:** usare il link come ripiego solo se il vecchio articolo o il nuovo non ha GUID.

**M3. I link salvati vengono alterati** [ESEGUITO]
`item_identity.rs:48-156`, usato in `models.rs` (`FeedItem::from_raw`). Il link da aprire è quello canonicalizzato: `https://x.com/#/art/1` diventa `https://x.com/`, `?p` diventa `?p=`, `%E0` diventa `%EF%BF%BD`, un host IPv6 perde le parentesi. **Correzione:** conservare l'URL originale in `link` e usare quello canonico solo per l'ID.

**M4. Errori di rete incomprensibili e fallback TLS inesistente** [ESEGUITO]
`crates/na-infra/src/http.rs:265-287`. Si usa solo `err.to_string()`, che in reqwest non include la causa. Risultati: DNS, connessione rifiutata e certificato danno lo stesso testo "error sending request for url" (nel tuo log compare 210 volte). Il fallback su errore TLS promesso dal README **non scatta mai**. Scatta invece se l'URL contiene "ssl" o "tls". **Correzione:** percorrere `source()` e usare `is_connect()`, `is_timeout()`.

**M5. Auto-discovery fragile** [ESEGUITO]
- `feed_fetcher.rs:107`: dopo un redirect, i link relativi si risolvono sull'URL di partenza e non su `final_url`. Feed esistente non trovato.
- `feed_fetcher.rs:161`: se `/rss.xml` risponde 500 la ricerca si ferma, anche se `/feed/` funziona. Vale anche per timeout o risposta troppo grande su un candidato.
- `http.rs:220, 254`: il fallback curl non riporta mai l'URL finale [CODICE].
- **Correzione:** usare `final_url` come base e proseguire con i candidati sugli errori HTTP e sui file troppo grandi.

**M6. Parsing meno tollerante del necessario** [ESEGUITO]
`feed_parser.rs:123-154, 276-291`, `feed_discovery.rs:73`
- Un solo byte non valido in un feed UTF-8 fa decodificare tutto come Windows-1252: "Città" diventa "CittÃ".
- Date con `CET`/`CEST`, senza fuso o nel formato `2026-11-30 10:00:00` vengono ignorate e l'articolo risulta di "adesso".
- `<guid isPermaLink="true">` senza `<link>`: nessun link. Link RSS relativi (`/rel/1`): non apribili.
- Feed UTF-16: il parser li legge, ma `looks_like_xml` li scarta prima. Stesso esito con BOM e un commento iniziale lungo.
- Il contenuto di `<style>` e `<script>` finisce nel testo. `<b>H</b>ello` diventa "H ello".
- **Correzione:** decodifica lossy se il documento dichiara UTF-8, ripieghi per date e link, scarto di `style` e `script`.

**M7. Un toast a ogni aggiornamento automatico** [CODICE]
`app.rs:965-981`. Anche i refresh automatici mostrano "Aggiornamento completato", o il toast di errore se un feed è rotto. Con il tuo intervallo di 1 minuto è un popup al minuto. Era già il punto M1 della vecchia analisi. **Correzione:** toast solo per i refresh manuali. Per gli automatici basta lo stato nella sidebar.

**M8. Finestra irraggiungibile o doppia**
- `app.rs:743-749, 303-306`: l'ID della finestra si registra solo all'apertura completata. Due clic rapidi sul tray aprono due finestre, e chiuderne una azzera `main_window` [CODICE]. **Correzione:** salvare subito l'ID restituito da `window::open`.
- `--start-hidden` senza tray disponibile: il processo resta vivo, invisibile e senza modo di aprirlo [ESEGUITO]. **Correzione:** in quel caso aprire la finestra.

**M9. Favicon: HTML salvato come icona** [ESEGUITO] la classificazione, [CODICE] il resto
`feed_link_extractor.rs:188-228`. Se il contenuto non è riconosciuto si accetta il suffisso dell'URL: una pagina HTML su `/favicon.ico` diventa `.ico`, resta in cache per sempre e impedisce nuovi tentativi. Il README parla di "sniffing magic-byte". Le tue 12 icone attuali sono valide. **Correzione:** accettare solo i magic byte.

**M10. Test: aree critiche scoperte e un test dipendente dal tuo PC** [ESEGUITO]
- Mai testati: `ReqwestHttpClient`, fallback curl, `parse_curl_http_response`, flush ritardato, chiusura con modifiche pendenti, file danneggiati, tutta `na-ui`. I bug A1-A4 e M4 vivono lì.
- `infra_tests.rs:554` legge i tuoi dati reali in `$HOME`. **Fallisce** se non hai articoli salvati (provato), e in CI esce subito risultando verde senza verificare nulla.
- **Correzione:** fixture anonime nel repo e un server HTTP locale per il client.

**M11. UI: lavoro inutile a ogni evento** [CODICE], effetto visivo [SOSPETTO]
- `app.rs:1488-1502`: ogni movimento del mouse produce un messaggio e ricostruisce la vista, anche senza trascinamento. Ogni messaggio crea anche un nuovo receiver broadcast (`:1508`).
- `app.rs:373-380`: ogni evento di refresh copia l'intero catalogo e rilancia le richieste di icone mancanti.
- **Correzione:** ascoltare il mouse solo durante il trascinamento. Accorpare gli eventi di refresh.

**M12. Processi zombie** [ESEGUITO]
`crates/na-infra/src/desktop.rs:415-425`. `xdg-open` non viene mai atteso: 3 link aperti, 3 processi `<defunct>` finché l'app resta viva. **Correzione:** `wait()` in un thread o in un task Tokio.

### Gravità bassa

| # | Dove | Problema | Correzione |
|---|---|---|---|
| B1 | `docs/audit-2026-09-29.md` | Descrive QML e Python, non più esistenti [CODICE] | Eliminare |
| B2 | 33 righe nei sorgenti | Commenti che rimandano a file Python/QML cancellati, più appunti del modello ("wait: let's match Python", `item_identity.rs:173-176`) [CODICE] | Ripulire |
| B3 | `settings_store.rs:96,123`, `settings.rs:130`, `refresh_state.rs:14-36,90`, `http.rs:86`, `feed_manager.rs:244`, `AppMeta::LICENSE` | Codice non usato in produzione: `update_json`, `with_json_changes`, `reset`, `as_str`, snapshot, `with_waf_fallback`, `save` [CODICE] | Eliminare, adeguando i test |
| B4 | `crates/na-ui/Cargo.toml` | `serde_json` non usata [ESEGUITO] | Rimuovere |
| B5 | `desktop.rs:238`, `icons.rs:121` | `rasterize_svg` duplicata identica; `73.0` ripetuto in `app.rs:1391,2188` [CODICE] | Unificare |
| B6 | `feed_serializer.rs:125`, `app.rs:619` | Campo `enabled` e `max_items_per_feed` senza controllo in UI: funzioni a metà [CODICE] | Esporli o documentarli |
| B7 | `constants.rs:9` | Versione duplicata rispetto a Cargo.toml; la release non controlla che il tag coincida [CODICE] | `env!("CARGO_PKG_VERSION")` e controllo nel workflow |
| B8 | `diagnostics.rs:145-153` | `NEWS_AGGREGATOR_LOG_LEVEL=WARNING` spegne tutto il log: 0 righe [ESEGUITO] | Mappare `WARNING` su `warn` |
| B9 | `feed_discovery.rs:124` | Un feed con "Just a moment" nei primi 2 KB è scambiato per Cloudflare [ESEGUITO] | Saltare il controllo sugli XML |
| B10 | `app.rs:1243` | Scala testo limitata a 0,75-1,5 in UI ma 0,5-2,0 nelle impostazioni [CODICE] | Allineare |
| B11 | `widgets.rs:403` | Testo tagliato con larghezza stimata: "Tutti gli arti…" con spazio libero [ESEGUITO] | Usare il clipping del layout |
| B12 | repo | Licenza GPL dichiarata ma manca il file `LICENSE`; manca `rust-version` (servono let-chains e `as_chunks`); README senza opzioni CLI, variabili d'ambiente e requisiti (`curl`, `xdg-open`, librerie di build) [CODICE] | Aggiungere |
| B13 | `install.sh:20,27,47` | Ignora `CARGO_TARGET_DIR`, `Exec=` non protetto dagli spazi [CODICE] | Correggere |
| B14 | `ci.yml` | Clippy senza `--locked`; action non bloccate a SHA [CODICE] | Correggere |
| B15 | Dipendenze | iced 0.13 (c'è 0.14), reqwest 0.12 (0.13), resvg 0.42 (0.50), image 0.24 (0.25); 560 pacchetti, 3 versioni di `ttf-parser` [ESEGUITO] | Aggiornare solo dopo i test, iced per ultimo |
| B16 | `http.rs:361-393` | Con un proxy HTTP, la risposta `200 Connection established` verrebbe presa per quella finale [SOSPETTO] | Testare con un proxy |
| B17 | Disco locale | `target/` 7,3 GB, `.venv/` 492 MB della vecchia versione (entrambi ignorati da git) [ESEGUITO] | `cargo clean`, eliminare `.venv` |

---

## 3. Piano di pulizia

Ordinato dal più sicuro al più invasivo. Ogni fase è indipendente e va in un suo commit, con test che falliscono prima e passano dopo.

| Fase | Contenuto | Punti | Rischio | Stima |
|---|---|---|---|---|
| **1. Dati e sicurezza** | Copia dei file danneggiati, istanza singola, blocco SVG e limiti immagini, condizione del workflow | A2, A3, A4, A5, M9 | Basso | 5-6 h |
| **2. Parser dei feed** | Guru3D, autore, link, `strip_html` lineare, encoding, date, ripieghi sui link | A1, A6, A7, M1, M6, B9 | Basso-medio | 5-6 h |
| **3. Rete e discovery** | Cause degli errori, TLS, redirect, candidati, zombie, test con server locale | M4, M5, M12, B16 | Medio | 4-5 h |
| **4. UI** | Toast, finestra doppia o invisibile, mouse, eventi accorpati | M7, M8, M11, B10, B11 | Medio | 3-4 h |
| **5. Codice morto e documenti** | Rimozioni, commenti, duplicati, README, LICENSE, CI, log | B1-B5, B7, B8, B12-B14, B17 | Molto basso | 2-3 h |
| **6. Identità e link** | Link originale separato da quello canonico, niente eredità dello stato letto tra GUID diversi | M2, M3 | Medio: tocca i dati salvati | 3 h |
| **7. Test e funzioni a metà** | Fixture al posto dei dati reali, test su flush e chiusura, controllo per `enabled` | M10, B6 | Basso | 3-4 h |
| **8. Dipendenze maggiori** | reqwest, resvg, image, poi iced 0.14 (tocca anche `rust-suite-common`) | B15 | Alto | 1-2 giorni |

Consiglio: **1, 2 e 3 subito**, poi 4 e 5. La 6 dopo un backup di `feeds.json`. La 8 solo se serve davvero.
