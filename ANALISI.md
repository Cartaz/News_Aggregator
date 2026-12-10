# Analisi del progetto News Aggregator

Data: 10 dicembre 2026. Oggetto: le modifiche non ancora in `main`:

- branch `perf/120hz-wgpu` (8 commit su `eec6c2a`: rendering wgpu, `ModalHost`, `FlatPanel`, log virtualizzato, salvataggi asincroni delle impostazioni);
- worktree `slim/code-slimmer-2026-12-10` (`../News_Aggregator-slim`, modifiche non committate: -57 righe);
- branch `feat/wgpu-renderer-feature` di `rust-suite-common` (non pubblicato), da cui il primo dipende.

Sostituisce l'analisi del 2 dicembre, che resta nella cronologia git.

Etichette: **[ESEGUITO]** riprodotto lanciando app, test o misure; **[CODICE]** verificato leggendo il codice; **[SOSPETTO]** ipotesi non verificata.

---

## Stato al 10 dicembre 2026

Tutte le fasi 1-6 sono state eseguite nello stesso branch; i punti qui sotto descrivono il codice **prima** delle correzioni.

- **A1**: la feature `wgpu` è in `rust-suite-common` (`a070dbe`, PR #4) e `[patch]` è stato tolto.
- **A3**: Vulkan per default, senza il driver Vulkan su CPU (lavapipe). Se Vulkan non trova una GPU, l'app salva i dati e riparte con OpenGL (o, come ultima risorsa, con Vulkan su CPU). PSS a finestra aperta 30 MiB, in tray dopo la chiusura 25 MiB.
- **M1**: ogni salvataggio scrive i valori più recenti, anche se parte in ritardo. Se il salvataggio fallisce, la scelta resta valida per la sessione e si riprova alla modifica successiva e alla chiusura.
- **B7**: il log va di nuovo a capo quando la finestra cambia larghezza, contando i caratteri larghi e le tabulazioni, e tiene la stessa riga in cima.
- Trovati dalla code review e corretti: variabili d'ambiente dell'app non più passate ai programmi aperti con `xdg-open`, ombre che comparivano 250 ms dopo l'apertura della finestra, elementi evidenziati o barre di scorrimento bloccate sotto un dialogo, "Copia" che svuotava gli appunti prima del caricamento del log.

---

## Riassunto

1. Il lavoro è valido e va tenuto: clippy e i 82 test passano, l'app wgpu parte, si chiude e va in tray correttamente. Il codice di snellimento è corretto (comportamento identico, verificato riga per riga).
2. Il branch wgpu **non può andare in `main` così**: `Cargo.toml` punta a una cartella locale (`../rust-suite-common`) e `cargo fmt --check` fallisce, quindi la CI è rossa e nessun altro può compilarlo.
3. **Regressione di RAM** rispetto a `main`: wgpu carica anche il backend OpenGL (`libLLVM` + `libgallium`, ~18 MiB) che resta in memoria pure in tray. PSS a finestra aperta 53 MiB (main 38), in tray dopo la chiusura 48 MiB (main 21).
4. Due bug di logica introdotti: i salvataggi asincroni delle impostazioni possono finire in ordine sbagliato, e con un dialogo aperto le operazioni sullo scroll della lista vengono perse.
5. Tutto si sistema con correzioni mirate (circa mezza giornata) senza toccare i guadagni di latenza.

---

## 1. Cosa funziona

| Prova | Esito |
|---|---|
| `cargo clippy --workspace --all-targets --locked -D warnings` | OK [ESEGUITO] |
| `cargo test --workspace --locked` | OK, 82 test [ESEGUITO] |
| `cargo fmt --all --check` | **FALLISCE**: 3 punti in `app.rs`, 2 in `widgets.rs` [ESEGUITO] |
| `cargo build --release --locked` | OK, binario 20,4 MB (main 16,5 MB) [ESEGUITO] |
| `rust-suite-common` (branch wgpu): clippy e test con feature `tiny-skia` e `wgpu` | OK; `cargo fmt --check` **fallisce** in `window_root.rs` [ESEGUITO] |
| Avvio in KWin virtuale isolato con copia dei tuoi dati, tray, apertura, chiusura in tray, SIGTERM | OK, uscita 0 [ESEGUITO] |
| Latenza (benchmark `.perf-bench`, N=1000) | 20/20 interazioni rapide sotto 8,334 ms, p99 peggiore 7,08 ms (report del 6 dicembre) |

RAM misurata in KWin virtuale 1920×1080, stessi dati (PSS) [ESEGUITO]:

| Stato | main (tiny-skia) | perf/120hz-wgpu | wgpu con solo Vulkan |
|---|---:|---:|---:|
| Avvio nascosto in tray | 13,6 MiB | 13,3 MiB | 13,3 MiB |
| Finestra aperta | 38,0 MiB | **53,5 MiB** | 29,8 MiB |
| Chiusa in tray | 20,7 MiB | **48,2 MiB** | 25,1 MiB |

---

## 2. Problemi

### Gravità alta

**A1. `Cargo.toml` dipende da una cartella locale** — `Cargo.toml:51-53` [CODICE]
`[patch]` sostituisce `suite-ui` con `../rust-suite-common/crates/suite-ui`, che esiste solo su questo PC e contiene un commit mai pubblicato (`04e4aeb`). In CI e su ogni altro clone la compilazione fallisce.
*Correzione*: pubblicare e unire in `rust-suite-common` la feature `wgpu`, aggiornare `rev` e togliere `[patch]`.

**A2. Formattazione non conforme** — `crates/na-ui/src/app.rs:1263,3157`, `crates/na-ui/src/widgets.rs:781,1053`; `rust-suite-common/crates/suite-ui/src/window_root.rs:7` [ESEGUITO]
La CI esegue `cargo fmt --check` come primo controllo: fallisce.
*Correzione*: `cargo fmt --all` in entrambi i repo.

**A3. Il backend OpenGL viene caricato senza servire** — `Cargo.toml:30` (iced con `wgpu`), avvio in `crates/na-ui/src/main.rs` [ESEGUITO]
`iced_wgpu` crea l'istanza con `Backends::all()`: anche se sceglie Vulkan, inizializza EGL, che carica `libLLVM.so` (13,5 MiB) e `libgallium.so` (5 MiB). Queste librerie non vengono mai scaricate, quindi restano anche quando la finestra è chiusa. Con `WGPU_BACKEND=vulkan` la finestra aperta pesa meno di `main` (29,8 contro 38 MiB).
*Correzione*: usare Vulkan per default quando `WGPU_BACKEND` non è impostata, e ripartire con OpenGL se Vulkan non trova una scheda video.

### Gravità media

**M1. Salvataggi delle impostazioni in ordine sbagliato** — `crates/na-ui/src/app.rs:765-794, 954-994, 1064-1080, 1528-1553` [CODICE]
Filtro "non letti", larghezza sidebar e geometria finestra ora si salvano con un `spawn_blocking` per ogni modifica. Due modifiche rapide allo stesso valore (doppio clic sul filtro, frecce ripetute sulla sidebar) partono in parallelo e possono finire al contrario: nel file resta il penultimo valore. Inoltre ogni risposta sovrascrive `self.settings` con una copia che può essere più vecchia dello stato a schermo, e in caso di errore il filtro torna a un `prev` ormai superato.
*Correzione*: un solo salvataggio alla volta. Se arriva una modifica mentre un salvataggio è in corso, al termine se ne fa un altro con i valori più recenti. Le risposte non sovrascrivono più lo stato locale.

**M2. Con un dialogo aperto lo scroll della lista si perde** — `crates/na-ui/src/widgets.rs:804-822` [CODICE]
`ModalHost::operate` inoltra le operazioni solo al livello attivo. Con un dialogo aperto, `keep_article_scroll` (ridimensionamento finestra) e gli altri `scroll_to` sulla lista articoli non arrivano mai alla lista, che resta in una posizione diversa da quella che l'app crede (`article_scroll_y`). Prima (`stack` dentro `window_root`) raggiungevano tutti i livelli.
*Correzione*: inoltrare le operazioni a tutti i livelli presenti, come prima. Gli eventi restano solo al livello attivo, che è la parte che fa risparmiare tempo.

### Gravità bassa

**B1. Codice duplicato da `suite-ui`** — `crates/na-ui/src/widgets.rs:734-753, 846-858` [CODICE]
`ModalHost` ricopia l'operazione `Typing` di `suite_ui::window_root`, che con wgpu fa solo questo ed è ancora disponibile.
*Correzione*: avvolgere `ModalHost` in `window_root` ed eliminare la copia.

**B2. Misure del dialogo scritte due volte** — `crates/na-ui/src/widgets.rs:520-522` e `721-731` [CODICE]
`modal_panel_bounds` ricalcola la dimensione di `modal_surface`. Se una cambia, il velo scuro copre il dialogo o lascia un buco.
*Correzione*: una sola funzione per la dimensione, usata da entrambe.

**B3. Livello vuoto per il toast nascosto** — `crates/na-ui/src/widgets.rs:985-1005` [CODICE]
Con il toast nascosto si crea comunque un livello 1×1. Il commento parla di `clip_mask.clear()`, che esiste solo in tiny-skia.
*Correzione*: creare il livello solo quando c'è un toast.

**B4. Test che non verifica quello che dice** — `crates/na-ui/src/widgets.rs:1053-1105` [CODICE]
Il confronto degli indirizzi di `tree.children[0]` non dimostra che lo stato è stato conservato. Il commento a metà test è un residuo senza senso.
*Correzione*: verificare che lo stato interno (contenuto del campo di testo) sopravviva al cambio.

**B5. Errori di salvataggio della geometria ignorati** — `crates/na-ui/src/app.rs:1548-1553` [CODICE]
*Correzione*: confluisce nella correzione di M1.

**B6. Documentazione non allineata** — `README.md:3,14,89-93`, `Cargo.toml:56`, `crates/na-ui/src/widgets.rs:455-460` [CODICE]
Il README descrive ancora `tiny-skia` su `wl_shm` e la RAM di `main`. `Cargo.toml` dice «minimal binary size» con `opt-level = 3`. Il commento di `live_panel` cita un caso (dialogo aperto) che il codice non gestisce.
*Correzione*: aggiornare testi e numeri con le misure nuove.

**B7. Testo del log non riadattato al ridimensionamento** — `crates/na-ui/src/app.rs:1240-1245` [CODICE]
Le righe vanno a capo in base alla larghezza calcolata all'apertura. Se la finestra si stringe sotto ~700 px con il log aperto, la fine delle righe lunghe si taglia. È un caso raro, e "Copia" copia sempre il testo completo.
*Correzione*: nessuna per ora; annotato.

### Lavoro di snellimento (worktree `slim/code-slimmer-2026-12-10`)

Le 4 modifiche (footer dei dialoghi, `refresh_cancelled`, `header_str` per `Content-Type`, `let-else`) sono equivalenti al codice originale [CODICE]. Per `Content-Type`: prima un header assente, non UTF-8 o vuoto dava `""`, ora `header_str(..)` dà `None` e `unwrap_or_default()` dà `""`, cioè lo stesso. L'unico rischio è che restino non committate in un worktree separato.
*Correzione*: portarle nel branch wgpu (nessun conflitto con le altre modifiche).

---

## 3. Piano di pulizia

| Fase | Contenuto | Rischio | Sforzo |
|---|---|---|---|
| 1 | A2 formattazione; snellimento nel branch | nullo | 10 min |
| 2 | A1: PR in `rust-suite-common`, `rev` aggiornata, via il `[patch]` | basso | 30 min |
| 3 | A3: Vulkan come default, OpenGL come riserva | basso | 1 h con le misure |
| 4 | M1 + B5: salvataggi uno alla volta | medio | 1 h |
| 5 | M2 + B1 + B2 + B3 + B4: `ModalHost` | medio | 1 h |
| 6 | B6: README e commenti | nullo | 20 min |
| 7 | Benchmark di latenza e RAM completo, confronto con la baseline wgpu | — | 1 h |
