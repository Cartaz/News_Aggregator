# News Aggregator (v2.0.0 — Native Rust)

Aggregatore desktop **RSS/Atom esclusivamente testuale** per Linux / KDE Plasma Wayland, riscritto integralmente in **Rust nativo** con interfaccia **Dark Neumorphism** (`iced::daemon` + `tiny-skia` su `wl_shm` tramite [`Cartaz/rust-suite-common`](https://github.com/Cartaz/rust-suite-common)).

## Caratteristiche Principali

- **Solo testo puro**: nessun rendering HTML/Markdown/RichText, nessuna immagine o pubblicità inline.
- **Compatibilità al 100% con i dati utente esistenti**: legge e preserva `$XDG_CONFIG_HOME/news-aggregator/settings.json`, `$XDG_DATA_HOME/news-aggregator/feeds.json`, `$XDG_DATA_HOME/news-aggregator/site-icons/` e `$XDG_STATE_HOME/news-aggregator/app.log` senza migrazioni distruttive.
- **Identità articoli deterministica (SHA-1)**: priorità `guid` → URL canonico (senza frammenti né parametri di tracking `utm_*`, `fbclid`, `gclid`, `dclid`, `mc_cid`, `mc_eid`) → fallback titolo/data UTC; articoli senza data non risalgono mai in cima (`min(new, old)`).
- **Persistenza a due velocità**: mutazioni catalogo (`add`/`remove`/`update_feed`) scritte atomicamente prima del commit; refresh e stato letto con debounce `2.0 s`, batching su `refresh_all` e flush obbligatorio su shutdown.
- **HTTP moderno con fallback WAF pigro**: `reqwest` (`rustls`, `gzip`, `deflate`, `brotli`, connection pooling, conditional `ETag`/`Last-Modified` e HTTP `304`, limite streaming `10 MiB`, cancellazione istantanea via `CancellationToken`) con tier-2 fallback pigro solo su `403`/`503`, challenge Cloudflare o errori TLS.
- **Auto-discovery feed & favicon monocromatiche**: `<link rel="alternate">`, fallback `<a>` stesso sito, percorsi root standard, override Bloomberg / The Economist, cache favicon con sniffing magic-byte, sentinella `.miss` (TTL `6 h`) e colorizzazione monocromatica `#FF6600` luminance-preserving.
- **System Tray StatusNotifierItem & Close-to-Tray**: badge dinamico `64×64` ARGB32 (`0..99+` in `#FF6600` con contorno `#141414`), notifiche desktop D-Bus (`org.freedesktop.Notifications`) e chiusura finestra nel tray con rilascio completo del framebuffer Wayland (**~12.2 MiB PSS**).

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

## Compilazione e Installazione

```bash
./install.sh
```

Oppure manualmente:

```bash
cargo build --release --locked
./target/release/news-aggregator
```

## Benchmark Comparativo (CachyOS / KDE Plasma Wayland)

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
