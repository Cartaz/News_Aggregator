# News Aggregator

Aggregatore desktop **RSS/Atom esclusivamente testuale** per Linux / KDE Plasma Wayland, scritto in **Rust** con interfaccia **Dark Neumorphism** (`iced::daemon` disegnato dalla GPU con `wgpu` tramite [`Cartaz/rust-suite-common`](https://github.com/Cartaz/rust-suite-common)).

## Caratteristiche Principali

- **Solo testo puro**: nessun rendering HTML/Markdown/RichText, nessuna immagine o pubblicità inline.
- **Compatibilità al 100% con i dati utente esistenti**: legge e preserva `$XDG_CONFIG_HOME/news-aggregator/settings.json`, `$XDG_DATA_HOME/news-aggregator/feeds.json`, `$XDG_DATA_HOME/news-aggregator/site-icons/` e `$XDG_STATE_HOME/news-aggregator/app.log` senza migrazioni distruttive. Un file danneggiato viene copiato in `<nome>.corrupt-<data>` prima di essere riscritto.
- **Istanza unica**: un secondo avvio mostra la finestra già aperta, così due processi non si sovrascrivono i dati.
- **Identità articoli deterministica (SHA-1)**: priorità `guid` → URL canonico (senza frammenti né parametri di tracking `utm_*`, `fbclid`, `gclid`, `dclid`, `mc_cid`, `mc_eid`) → fallback titolo/data UTC; articoli senza data non risalgono mai in cima (`min(new, old)`).
- **Persistenza a due velocità**: mutazioni catalogo (`add`/`remove`/`update_feed`) scritte atomicamente prima del commit; refresh e stato letto con debounce `2.0 s`, batching su `refresh_all` e flush obbligatorio su shutdown.
- **HTTP moderno con fallback WAF pigro**: `reqwest` (`rustls`, `gzip`, `deflate`, `brotli`, connection pooling, conditional `ETag`/`Last-Modified` e HTTP `304`, limite streaming `10 MiB`, cancellazione istantanea via `CancellationToken`) con fallback pigro a `curl` solo su `403`/`503`, challenge Cloudflare o errori TLS. I certificati sono verificati contro le radici di sistema.
- **Auto-discovery feed & favicon monocromatiche**: `<link rel="alternate">`, fallback `<a>` stesso sito, percorsi root standard, override Bloomberg / The Economist, cache favicon solo raster (`png`, `ico`, `gif`, `jpg`, massimo `1024×1024`; niente SVG o WebP), sentinella `.miss` (TTL `6 h`) e colorizzazione monocromatica `#FF6600` luminance-preserving.
- **System Tray StatusNotifierItem & Close-to-Tray**: badge dinamico `64×64` ARGB32 (`0..99+` in `#FF6600` con contorno `#141414`), notifiche desktop D-Bus (`org.freedesktop.Notifications`) e chiusura finestra nel tray con rilascio della finestra e della GPU (**~25 MiB PSS** dopo la chiusura, **~14 MiB** se avviata già nel tray).
- **Disegno su GPU sotto gli 8,3 ms (120 Hz)**: usa Vulkan. Se Vulkan non trova una scheda video, l'app riparte da sola con OpenGL. `WGPU_BACKEND=gl` (o `vulkan`) forza la scelta.

## Architettura Workspace

```text
News_Aggregator/
├── Cargo.toml
├── assets/icons/news-aggregator.svg
└── crates/
    ├── na-core/   # Dominio puro (zero UI/OS/rete): modelli, identità, parser, discovery, serializer, settings, view models
    ├── na-infra/  # Persistenza atomica XDG, HTTP/WAF, FeedManager, SiteIconService, logging rotante, tray & D-Bus
    └── na-ui/     # Shell iced::daemon Dark Neumorphism, lista virtualizzata, 5 modali, scorciatoie, segnali POSIX
```

## Scorciatoie da Tastiera

| Scorciatoia | Azione |
|---|---|
| `Ctrl+F` | Focus campo ricerca |
| `Ctrl+N` | Aggiungi feed |
| `Ctrl+R` | Aggiorna tutti i feed |
| `Ctrl+Shift+R` | Aggiorna il feed selezionato |
| `Ctrl+D` | Rimuovi il feed selezionato |
| `Ctrl+O` | Apri articolo nel browser (`http`/`https`) |
| `Ctrl+M` | Segna articolo selezionato come letto |
| `Ctrl+H` | Nascondi finestra nel tray |
| `Ctrl+Q` | Chiudi completamente l'applicazione |
| `↑` / `↓` | Navigazione intenzionale articoli |
| `Alt+←` / `Alt+→` | Ridimensiona pannello sorgenti |
| `Esc` | Chiudi modale attivo |

## Opzioni e Configurazione

| Opzione | Effetto |
|---|---|
| `--start-hidden` | Parte nel tray (se il tray non c'è, apre la finestra) |
| `--no-tray` | Non registra l'icona nel tray |
| `--no-autostart` | Non aggiorna i feed all'avvio |
| `--bench-core` | Misura la pipeline di parsing e termina |

| Variabile | Effetto |
|---|---|
| `NEWS_AGGREGATOR_LOG_LEVEL` | Livello del log: `ERROR`, `WARNING`, `INFO` (predefinito), `DEBUG`, `TRACE` |
| `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME` | Cartelle di impostazioni, dati e log |
| `TOKIO_WORKER_THREADS`, `MALLOC_ARENA_MAX` | Limiti di thread e memoria (predefinito `2`) |

Quasi tutte le impostazioni si modificano dall'applicazione. Solo in `settings.json`: `max_items_per_feed` (da `1` a `500`, predefinito `50`), il numero di articoli conservati per feed. Gli articoli più vecchi di 48 ore non vengono mostrati.

Da «Modifica feed» si può escludere una sorgente dagli aggiornamenti (compare «In pausa»).

## Requisiti

- Compilazione: Rust ≥ 1.89, `pkg-config`, `libxkbcommon`, `wayland` (su Debian/Ubuntu `pkg-config libxkbcommon-dev libwayland-dev`).
- Esecuzione: sessione Wayland, certificati di sistema (`ca-certificates`), `xdg-open` per aprire gli articoli, `curl` ≥ 7.63 per il fallback (opzionale), un tray StatusNotifierItem (opzionale).

## Compilazione e Installazione

```bash
./install.sh
```

Oppure manualmente:

```bash
cargo build --release --locked
./target/release/news-aggregator
```

## Benchmark della v2.0.0 (CachyOS / KDE Plasma Wayland)

| Metrica | Prima (Python / PySide6) | Dopo (Rust v2.0.0) | Miglioramento |
|---|---:|---:|---:|
| Pipeline core (50 articoli: parse + dedup + JSON) | `83.86 ms` | **`0.75 ms`** | **112.6× più veloce** |
| Cold start | `470 ms` | **`26 ms`** | **18.1× più veloce** |
| Chiusura ordinata (`SIGTERM`) | `322 ms` | **`5 ms`** | **64.4× più veloce** |
| RAM finestra aperta (`Pss` / `Rss` / `Private_Dirty`) | `183.5 / 214.8 / 91.5 MiB` | **`34.9 / 38.8 / 26.4 MiB`** | **-81.0% PSS** |
| RAM in tray (finestra chiusa, `Pss`) | ~150+ MiB | **`12.2 MiB`** | **-92% PSS** |
| Thread OS (finestra / tray) | `22` | **`8 / 5`** | **-64% / -77%** |
| CPU idle (finestra aperta) | `12.5%` | **`0.00%`** | **0% idle** |
| Spazio su disco (`.venv` vs binario `--release`) | `492 MiB` | **`13 MiB`** | **37.8× più leggero** |

## Disegno su GPU (1920×1052, Intel Arc)

| Metrica | v2.1.1 (`tiny-skia`, CPU) | v2.2.0 (`wgpu`, Vulkan) |
|---|---:|---:|
| Interazioni rapide sotto 8,334 ms (p99) | 8/20 (peggiore `16.1 ms`) | **20/20** |
| RAM finestra aperta (`Pss`) | `38.0 MiB` | **`30.0 MiB`** |
| RAM in tray dopo la chiusura (`Pss`) | `20.7 MiB` | `25.5 MiB` |
| RAM avvio nel tray (`Pss`) | `13.6 MiB` | `13.8 MiB` |
| Binario `--release` | `16.5 MB` | `20.4 MB` |

RAM misurata in KWin virtuale con gli stessi dati. In tray restano in memoria le parti del programma usate per disegnare: il sistema le può liberare se serve.

## Licenza

[GPL-3.0-or-later](LICENSE).
