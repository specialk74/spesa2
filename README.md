# SpesaApp (Rust + Leptos)

Port in Rust di [specialk74/Spesa](https://github.com/specialk74/Spesa): lista della spesa web
con notifica Telegram quando la spesa è finita.

Tutto è in Rust, anche l'interfaccia: le pagine sono componenti [Leptos](https://leptos.dev)
generati sul server (SSR) e resi interattivi nel browser tramite WebAssembly.
Niente jQuery; l'unico JavaScript scritto a mano sono tre righe che scelgono il tema chiaro o
scuro come il telefono (`THEME_SCRIPT` in `src/app.rs`, colori scuri in fondo a
`style/main.css`). Da fuori arriva solo il CSS di Bootstrap 5.3.

## Struttura

| File                     | Contenuto |
|--------------------------|-----------|
| `src/model.rs`           | tipi e logica condivisi server/browser: aree iniziali, colori, suggerimenti |
| `src/app.rs`             | interfaccia: pagine, form, autocompletamento |
| `src/app/areas.rs`       | pagina `/aree`: aree, negozi, sequenze |
| `src/areas.rs`           | aree e negozi nel database (solo server) |
| `src/api.rs`             | server function chiamate dall'interfaccia |
| `src/db.rs`              | accesso SQLite (solo server) |
| `src/icons.rs`           | icone disegnate in SVG (niente file immagine) |
| `src/alexa.rs`           | importazione dalla lista della spesa di Alexa |
| `tools/alexa_login.py`   | login Amazon (una volta sola) per l'importazione da Alexa |
| `src/main.rs`            | server web (axum) |
| `src/bin/init_db.rs`     | crea il database da `lista.txt` |
| `src/notify.rs`          | notifica Telegram ("Spesa finita...") e controllo dei backup (solo server) |
| `style/main.css`         | stile (unico file, sopra Bootstrap) |

Il database è lo stesso della versione Python: il `database.db` esistente funziona così com'è.
All'avvio il server lo porta in modalità WAL (`db::use_wal`): letture e scritture non si bloccano
più a vicenda e ogni salvataggio fa una sola scrittura sincronizzata, importante sulla scheda SD
del Raspberry Pi. Accanto a `database.db` compaiono `database.db-wal` e `database.db-shm`: per
copiarlo si usa `sqlite3 database.db ".backup copia.db"` (come fa `tools/backup-db.sh`), non
`cp` del solo `database.db`. L'app Python e `sqlite3` funzionano anche così.

## Requisiti

```sh
rustup target add wasm32-unknown-unknown
cargo install cargo-leptos --locked
```

## Sviluppo

```sh
cargo leptos watch -- --path ~/spesa-data     # ricompila e ricarica la pagina a ogni modifica
cargo test --features ssr                     # test
cargo leptos build --release && node tests/e2e/run.mjs   # test dell'interfaccia in Chrome
```

`tests/e2e/run.mjs` prova l'interfaccia vera (server + WASM) in Chrome headless, con lo schermo
touch di un telefono, su un database di prova creato da zero: tocco e "Annulla", avviso che
sparisce, pressione lunga e rinomina, nome già usato, scorrimento, dissolvenza della riga presa
(la riga sotto non si muove prima e non fa scatti), doppio tocco, festa finale, catalogo,
suggerimenti, navigazione e console senza errori. Serve Node 22.13+ (niente pacchetti npm);
Chrome si trova da solo o con `$CHROME`; `--only <testo>` ne lancia solo alcuni.

Poi apri http://localhost:9080/spesa.

## Build e avvio

```sh
cargo leptos build --release
./target/release/spesa --port 9080 --path ~/spesa-data
```

- `/spesa`: prodotti da rimettere in lista (quelli comprati più di una volta), più il form per aggiungere.
  In cima, **"Da ricomprare"** propone i prodotti che è ora di ricomprare in base a quanto spesso li
  prendi: per ogni prodotto calcola l'intervallo tipico tra due acquisti (mediana degli ultimi 5) e lo
  propone dal 90% di quell'intervallo, con l'indicazione "ogni settimana · ultima volta 8 giorni fa".
  Toccare la riga lo mette in lista; la **×** ("non ora") lo nasconde per un altro intervallo;
  **"Tutti in lista"** (con almeno due proposte) li mette in lista tutti insieme, con "Annulla".
  Servono almeno due acquisti registrati con l'ora per prodotto
- `/spesa2`: la lista della spesa, raggruppata e colorata per area (dentro ogni area, in ordine alfabetico). In fondo, **"Tolti di
  recente"** mostra gli ultimi 20 prodotti tolti, dal più recente, con l'ora ("oggi 10:32").
  Toccare la riga rimette il prodotto in lista se è stato tolto per sbaglio
- `/registro` (link "Registro della lista" in fondo a `/spesa2`): cosa è successo alla lista
  negli ultimi 30 giorni, dal più recente: prodotti **messi in lista**, **presi**, **tolti dalla
  lista** (un "Annulla") ed **eliminati**, con l'ora e da dove (**app**, **Alexa**, "Tutti in
  lista", "Annulla"). Il registro è circolare: a ogni modifica le voci più vecchie di 30 giorni
  vengono cancellate (tabella `log` del database). Le stesse righe finiscono anche nel log del
  servizio (`lista: Banane: messo in lista (Alexa)`), e la sincronizzazione con Alexa scrive i
  nomi dei prodotti che ha spostato (`alexa: 2 item(s) moved to the list: banane, pomodorini`)
- `/aree` (link "Aree e negozi" in fondo a `/spesa2`): le **aree** dei negozi (Verdure, Pane,
  Surgelati...) e la loro **sequenza in ogni negozio**. Le aree sono comuni a tutti i negozi; si
  spostano con le frecce o trascinandole dalla maniglia a sinistra (vicino al bordo dello schermo la
  pagina scorre da sola). Toccando un'area si rinomina e si vedono i suoi
  prodotti, da spostare in un'altra; un'area senza prodotti si può eliminare. L'area di un
  prodotto si cambia anche tenendolo premuto nella lista. Il vecchio numero di categoria non si vede
  più: resta nel database e serve solo, al primo avvio, a dare l'area ai prodotti già esistenti. In cima a
  `/spesa2` **ogni telefono sceglie il suo negozio** (resta memorizzato nel browser): la lista segue
  la sequenza di quel negozio. Senza negozio segue l'ordine in cui le aree sono state create
- il titolo nella barra in alto passa da una pagina all'altra
- **toccare una riga** fa l'azione della riga (preso, rimetti in lista...); in basso compare per
  5 secondi un avviso come **"Preso: Latte · Annulla"** per annullarla (anche "non ora" e
  "rimetti in lista": il conteggio degli acquisti torna come prima)
- su `/spesa2`, la riga del prodotto preso diventa verde, viene barrata e sfuma di lato tra i
  coriandoli (con una breve vibrazione sui telefoni Android); il suo spazio resta finché non è
  sparita del tutto, poi si chiude e il prodotto successivo sale. Quando prendi l'ultimo,
  coriandoli su tutto lo schermo e "Spesa finita! 🎉". Con "riduci movimento" attivo sul
  telefono la riga sfuma soltanto, senza coriandoli
- **solo un tocco** (dito giù e su, senza muoverlo) fa l'azione della riga: trascinare o scorrere
  non prende né rimette in lista niente
- **trascinare a destra** il nome di un prodotto della lista lo **accantona**: il nome segue il
  dito e diventa giallo quando basta; rilasciando prima torna al suo posto
- **accantonare** un prodotto della lista: trascinandolo a destra, o tenendo premuta la riga e
  scegliendo ⏸. Il prodotto
  passa in "Accantonati · alla prossima spesa" (toccandolo torna subito nella spesa): resta da
  comprare, ma non per questa spesa. Quando prendi l'ultimo prodotto non accantonato la spesa è
  chiusa: parte "Spesa finita...", festa nell'app, e gli accantonati tornano in lista da soli.
  Lo stesso se l'ultimo prodotto rimasto, invece di prenderlo, lo accantoni: la spesa è finita e
  il resto è per la prossima (purché in questa spesa tu abbia preso almeno un prodotto: solo
  accantonando, senza prendere niente, non si chiude nessuna spesa)
  Se un prodotto accantonato viene aggiunto di nuovo (dall'app o da Alexa), torna nella spesa
- **tenere premuta una riga** (mezzo secondo) permette di rinominare il prodotto e di cambiarne l'area: Invio o ✓
  salva, Esc o ✕ annulla. Se il nome è già di un altro prodotto, compare un errore e non cambia
  niente. Scorrere la pagina non attiva la modifica

### Aggiornamento automatico

Le pagine aperte si aggiornano da sole, in qualche decina di millisecondi, quando il database
cambia, chiunque lo modifichi: un altro telefono, l'app Python, Alexa, `sqlite3` a mano, oppure
un nuovo `database.db` copiato sopra quello vecchio.

- **Server** (`db::watch_changes`): il sistema operativo avvisa quando un file della cartella
  del database viene scritto, creato, cancellato o rinominato (inotify su Linux, FSEvents su
  macOS, tramite il crate `notify`); le letture non contano. Ogni avviso è confermato con
  `PRAGMA data_version`, che cambia solo quando una modifica è completa, e i browser sono
  avvisati con Server-Sent Events su `/api/events`. Senza avvisi il server non fa niente, salvo
  un controllo di sicurezza ogni minuto; se il sistema non offre le notifiche, torna a
  controllare ogni 500 ms.
- **Browser:** a ogni avviso ricarica i dati, senza perdere ciò che si sta scrivendo.
  Se la connessione cade (server riavviato, telefono in standby), il browser si riconnette
  da solo e ricarica i dati.

### Lista della spesa di Alexa

Con `--alexa` il server controlla la lista della spesa di Alexa ogni 30 secondi (`--alexa-interval`):
ogni prodotto trovato viene messo nella lista di SpesaApp e cancellato da quella di Alexa.
Quindi "Alexa, aggiungi il latte alla lista della spesa" finisce qui.

- Un prodotto già esistente viene riconosciuto anche se il nome ha maiuscole e minuscole diverse
  ("latte soia" → "Latte soia") e mantiene la sua area. Un prodotto nuovo va in
  "Varie": la correggi tenendolo premuto nella lista.
- Amazon ha chiuso l'API ufficiale delle liste il 1° luglio 2024. SpesaApp usa le stesse API interne
  dell'integrazione "Alexa Devices" di Home Assistant: potrebbero cambiare senza preavviso.

**Login (una volta sola, sul Mac).** Serve Python 3.13 o più recente e Google Chrome:

```sh
python3.13 -m venv .venv-alexa
.venv-alexa/bin/pip install aioamazondevices
.venv-alexa/bin/python tools/alexa_login.py alexa.json
```

Si apre una finestra di Chrome con la pagina di accesso di Amazon. Fai il login lì e completa
quello che Amazon chiede (captcha, verifica dell'identità via email o SMS, codice di verifica in
due passaggi). Quando hai finito la finestra si chiude da sola e lo script salva `alexa.json`.

Per controllare che funzioni, senza modificare nulla:

```sh
./target/release/spesa --alexa alexa.json --alexa-check    # mostra la lista di Alexa ed esce
```

Poi:

```sh
./target/release/spesa --port 9080 --path ~/spesa-data --alexa alexa.json
```

`alexa.json` contiene le chiavi della sessione Amazon: è leggibile solo dal proprietario e non va
messo nel repository (è in `.gitignore`). Il server rinnova da solo i cookie scaduti e li salva nel
file. Se il login viene revocato (cambio password, "esci da tutti i dispositivi"), il log mostra
`login Alexa non valido`: rifai il login.

Il server serve anche i file del frontend (`pkg/`). Li cerca, in quest'ordine:
in `--site <dir>`, poi nella cartella `site` accanto all'eseguibile, poi in `target/site`.

### Telegram e controllo dei backup

Con `--telegram` il server manda "Spesa finita..." su Telegram quando una spesa è chiusa, cioè
quando viene preso l'ultimo prodotto non accantonato (prima lo faceva il programma separato
`telegram_bot`, lanciato da cron). Le spese chiuse sono contate nella tabella
`shopping_sessions`; l'ultima già segnalata è in `last_session.txt` nella cartella dei dati, così
un riavvio non manda di nuovo il messaggio (al primo avvio il file viene creato senza mandare
niente). Il giorno dopo (24 ore più tardi) il messaggio viene cancellato dalla chat; quelli
ancora da cancellare sono in `telegram_to_delete.txt`, così sopravvivono a un riavvio (Telegram
permette a un bot di cancellare i suoi messaggi solo entro 48 ore). Legge `config.ini` nella
cartella dei dati, come l'app Python:

```ini
[DEFAULT]
TELEGRAM_TOKEN = 123456:ABC...
TELEGRAM_CHAT_ID = -100123456
```

Con `--alexa-announce <Echo>` (insieme ad `--alexa`), quando la spesa è chiusa anche Alexa lo
annuncia sugli Echo indicati. Il testo è `ALEXA_TEXT` in `config.ini` (es.
`ALEXA_TEXT = La spesa è finita, grazie!`), letto a ogni annuncio: si cambia senza riavviare;
senza, dice "La spesa è finita". Gli Echo: i nomi come li mostra `--alexa-devices`, separati da
virgole, oppure `*` per tutti gli Echo. Usa lo stesso login della lista di Alexa e l'API delle
routine dell'app Alexa (`alexa.amazon.<dominio>/api/behaviors/preview`, come Home Assistant):
non è un'API ufficiale di Amazon e potrebbe cambiare; se l'annuncio fallisce lo dice il log,
e il messaggio su Telegram parte comunque.

```sh
spesa --alexa alexa.json --alexa-devices                                   # elenca gli Echo
spesa --alexa alexa.json --alexa-announce '*' --alexa-say "Prova"          # annuncio di prova
spesa --path <cartella-dati> --alexa alexa.json --telegram --alexa-announce '*'
```

Con `--backup-status <file>` il server legge l'esito del backup notturno (il file di stato scritto
da `tools/backup-db.sh`, vedi sotto). Se il backup è fallito, o l'ultimo riuscito è più vecchio di
`--backup-max-age` ore (default 30: il backup notturno non parte più), l'app mostra un avviso
giallo in cima a tutte le pagine e, con `--telegram`, arriva un messaggio; un altro avvisa quando
il problema è risolto.

Lo stesso avviso (nell'app e su Telegram) segnala anche i problemi della lista di Alexa: subito
se il login non è più valido (va rifatto `tools/alexa_login.py`), dopo un'ora se la
sincronizzazione fallisce per altri motivi (rete, risposte inattese di Amazon), così un breve
disservizio non disturba. E ancora:

- **prova di ripristino**: con `--backup-status`, il server legge anche `db-restore-test.status`
  nella stessa cartella, scritto da `restore-db.sh --test --status` (cron settimanale, vedi
  "Backup dei database"). Avvisa se la prova è fallita o se l'ultima riuscita ha più di 8 giorni;
  se il file non c'è (prova non impostata) non dice niente;
- **aggiornamento automatico fallito**: se accanto al programma c'è `.release-fallita` (lasciato da
  `install-release.sh` quando una versione non si installa e viene annullata). Solo nell'app: il
  messaggio Telegram lo manda già lo script.

"Spesa finita..." parte appena la lista si svuota (il server si accorge di ogni modifica al
database appena succede, vedi "Aggiornamento automatico"); il file di stato del backup è controllato ogni 10 minuti (il
backup si fa una volta al giorno), e un messaggio Telegram non riuscito viene ritentato con la
stessa cadenza o alla modifica successiva della lista.

```sh
spesa --path <cartella-dati> --telegram --backup-status ~/spesa-rs/db-backup.status
```

L'altro programma:

```sh
cargo build --release --features ssr --bins

# crea database.db da lista.txt (CANCELLA le tabelle esistenti!)
./target/release/init_db --db database.db --lista lista.txt
```

## Versioni e pipeline (GitHub Actions)

Ogni push su `main` è una versione. Il numero lo calcola `tools/version.sh` dalla storia git,
senza commit da fare: MAJOR.MINOR vengono da `version` in `Cargo.toml` (si cambiano a mano per un
traguardo), PATCH cresce di uno a ogni commit dopo l'ultima modifica di quella riga. Esempio:
il commit che imposta `0.5.0` è la 0.5.0, i successivi 0.5.1, 0.5.2... Con modifiche non
committate il numero finisce con `+mod`. Il numero arriva al programma con la variabile
`SPESA_VERSION` (`tools/deploy-rpi.sh` e la pipeline la impostano) ed è mostrato nella barra in
alto; senza, la barra mostra la versione di `Cargo.toml`.

`.github/workflows/ci.yml`, a ogni push (e pull request):

1. `clippy` (server e WASM, senza avvisi) e test
2. frontend (`cargo leptos build --release`) e server per il Pi (`cargo zigbuild`, armv7 musl)
3. pacchetto `spesa-<versione>-armv7-unknown-linux-musleabihf.tar.gz`: `spesa`, `init_db`,
   `site/`, gli script `tools/backup-db.sh`, `install-release.sh`, `prune-backups.sh` e
   `restore-db.sh`, più il suo `.sha256`

Anche i test dell'interfaccia (`tests/e2e/run.mjs`) girano nella pipeline, in Chrome: se uno
fallisce non c'è release, e quindi niente arriva sul Pi.

Solo per i push su `main`, alla fine crea la **GitHub Release** `v<versione>` con il pacchetto e,
come note, i commit dalla release precedente. Il checkout deve avere tutta la storia
(`fetch-depth: 0`), altrimenti `tools/version.sh` si ferma con un errore invece di dare un
numero sbagliato.

Su GitHub restano solo le **ultime 5 release** (e i loro tag): a ogni nuova release la pipeline
cancella le più vecchie. Sono quelle a cui si può tornare con `--release`; una versione più
vecchia si ricompila dal suo commit (`tools/deploy-rpi.sh --local`). I pacchetti intermedi della
pipeline (artifact) scadono da soli dopo 14 giorni.

### Aggiornamenti delle dipendenze (Dependabot)

`.github/dependabot.yml`: ogni lunedì GitHub apre delle pull request con gli aggiornamenti delle
crate (minori e patch tutte insieme; Leptos a parte, perché anche un passaggio 0.8 → 0.9 può
richiedere modifiche al codice; le versioni maggiori ognuna per conto suo) e delle azioni di
GitHub. La pipeline le controlla (test dell'interfaccia compresi).

Gli aggiornamenti **minori e patch** si uniscono da soli: se tutta la pipeline è verde, il job
`automerge` di `ci.yml` unisce la pull request e fa ripartire la pipeline su `main` (un'unione
fatta con il token della pipeline non la fa partire da sola), che crea la release; il Pi la
installa da solo. Gli aggiornamenti **maggiori** restano aperti, da unire a mano su GitHub.
Attenzione: per le crate ancora a 0.x (es. `tower-http` 0.6 → 0.7) Dependabot considera
"minore" anche un cambio che in Rust è incompatibile: a proteggere sono la compilazione e i
test, e sul Pi il ritorno automatico alla versione precedente.

## Aggiornamento automatico del Raspberry Pi

Il Pi si aggiorna da solo: ogni 5 minuti (cron) `~/spesa-rs/install-release.sh --auto` guarda
l'ultima release di GitHub e, se è più nuova di quella in funzione:

1. la scarica e ne controlla il `.sha256`
2. fa il backup di programma e `site`, copia, `sync`, sostituisce e riavvia i servizi
3. verifica come `tools/deploy-rpi.sh` (servizi, pagine, `spesa.wasm`, versione, CSS, 304)
4. se qualcosa non va **torna da solo alla versione precedente**, la verifica, la segna come
   fallita (non la riprova ogni 5 minuti: aspetta la release successiva) e avvisa su Telegram
5. se va bene, aggiorna anche gli script di supporto e tiene gli ultimi 3 backup

Quindi: commit e push, la pipeline crea la release (circa 8 minuti), entro 5 minuti è sul Pi.
È il Pi a chiedere a GitHub: GitHub non ha credenziali per entrare nel Pi né nella rete di casa.
Non fa niente se in funzione c'è una versione più nuova (es. installata con `--local`), né
durante un `tools/deploy-rpi.sh` lanciato a mano. Il log è in `~/spesa-rs/auto-update.log`
(scrive solo quando installa qualcosa).

Installazione (una volta): copia `tools/install-release.sh` e `tools/prune-backups.sh` in
`~/spesa-rs`, crea `~/spesa-rs/update.env` da `tools/update.env.example` e aggiungi al crontab:

```sh
*/5 * * * * $HOME/spesa-rs/install-release.sh --auto >> $HOME/spesa-rs/auto-update.log 2>&1
```

A mano, sul Pi: `~/spesa-rs/install-release.sh --release 0.5.6` installa una versione precisa
(anche per tornare indietro; su GitHub ci sono le ultime 5).

## Deploy sul Raspberry Pi

Su un Raspberry Pi a 32 bit (armv7), soprattutto con un sistema operativo datato, la scelta più
sicura è un binario statico musl. Il frontend (WASM) non dipende dall'architettura.
Sostituisci `<utente>@<host>` e le cartelle con quelli del tuo Pi.

### In breve: `tools/deploy-rpi.sh`

Lo script fa tutti i passi descritti sotto: prende la versione da installare, fa il backup sul
Pi, copia, sostituisce, riavvia e verifica. Se la verifica fallisce, stampa i comandi per
tornare indietro.

```sh
cp deploy.env.example deploy.env     # una volta sola: indirizzo del Pi, servizi, porte
tools/deploy-rpi.sh                  # l'ultima release di GitHub (vedi "Versioni e pipeline")
tools/deploy-rpi.sh --release 0.5.1  # una delle ultime 5 release, anche per tornare indietro
tools/deploy-rpi.sh --local          # compila sul Mac (anche modifiche non committate)
tools/deploy-rpi.sh --css            # solo il frontend (es. style/main.css), senza riavvio
```

- **Dalla release** (normale): scarica il pacchetto creato dalla pipeline, ne controlla il
  `.sha256` e installa esattamente quello che la pipeline ha compilato e testato. Non compila
  niente: dura una decina di secondi. Senza `--release`, l'ultima release deve essere il tuo
  ultimo commit: se non lo è (push non fatto, pipeline ancora in corso) lo script si ferma
  invece di installare una versione più vecchia.
- **`--local`**: compila sul Mac come descritto sotto, con la stessa numerazione
  (`tools/version.sh`); servono gli strumenti della sezione seguente.
- **`--css`**: copia solo `site` (che contiene anche il WASM), quindi solo se sul Pi gira già la
  stessa versione: altrimenti lo script si ferma, perché pagina e WASM di versioni diverse
  bloccano la pagina.

Prima di sostituire i file lo script salva il programma e `site` attuali in
`~/spesa-rs/backup/*-prima-<data>`; dopo un deploy riuscito tiene solo gli ultimi 3
(`KEEP_BACKUPS` in `deploy.env`, `tools/prune-backups.sh`). Se il deploy fallisce non cancella
niente. Dopo la copia fa `sync`: la scheda SD del Pi, mentre scrive qualche MB, rallenta
tanto che SQLite risponderebbe "database is locked".

`deploy.env` è escluso da git. Serve l'accesso ssh con chiave e `sudo` senza password per
`systemctl` sul Pi. Il repository GitHub delle release è preso dal remote `origin` (o da
`GITHUB_REPO` in `deploy.env`).

### Cosa serve sul Mac (solo con `--local`)

```sh
rustup target add armv7-unknown-linux-musleabihf
cargo install cargo-zigbuild --locked && brew install zig    # oppure `cross`, che richiede Docker
```

### 1. Compilare

```sh
cargo leptos build --release            # frontend: target/site (JS, WASM, CSS)
cargo zigbuild --release --features ssr --bins --target armv7-unknown-linux-musleabihf
# con cross: cross build --release --features ssr --bins --target armv7-unknown-linux-musleabihf
```

I binari per il Pi finiscono in `target/armv7-unknown-linux-musleabihf/release/`
(`spesa`, `init_db`).

`.cargo/config.toml` imposta `LEPTOS_OUTPUT_NAME = "spesa"`: cargo-leptos lo fa da solo, ma
`zigbuild`/`cross` no. Senza, il server fa chiedere alle pagine `pkg/spesa_bg.wasm`, che non
esiste: le pagine si vedono, ma i bottoni non fanno niente (funzionano solo i link della barra).

### 2. Cosa copiare

| Cosa è cambiato | Da copiare | Riavvio |
|---|---|---|
| solo `style/main.css` | `target/site` | no: i file sono letti a ogni richiesta |
| codice Rust, dipendenze o `version` in `Cargo.toml` | `spesa` **e** `target/site` insieme | sì |

Server e WASM vanno aggiornati **insieme**: se la pagina generata dal server e il WASM non
combaciano (anche solo il numero di versione), la pagina si blocca.

### 3. Backup, copia e sostituzione

Prima si fa il backup, poi si copiano i file nuovi con un nome temporaneo e solo alla fine si
sostituiscono quelli vecchi, così il servizio non vede mai file a metà.

```sh
T=$(date +%Y%m%d-%H%M%S)
ssh <utente>@<host> "cd spesa-rs && mkdir -p backup &&
  cp -p spesa backup/spesa-prima-$T && cp -rp site backup/site-prima-$T"

scp target/armv7-unknown-linux-musleabihf/release/spesa <utente>@<host>:spesa-rs/spesa.new
scp -r target/site <utente>@<host>:spesa-rs/site.new

ssh <utente>@<host> "cd spesa-rs &&
  mv spesa.new spesa &&
  mv site site.old && mv site.new site && rm -rf site.old &&
  sudo systemctl restart spesa"
```

La prima installazione: `ssh <utente>@<host> mkdir -p spesa-rs`, poi copia `spesa`,
`target/site` (come `spesa-rs/site`) e, se usi Alexa, `alexa.json`. Avvio:

```sh
~/spesa-rs/spesa --port 9080 --path <cartella-dati> --site ~/spesa-rs/site \
  --alexa ~/spesa-rs/alexa.json --telegram --backup-status ~/spesa-rs/db-backup.status
```

Per tenerlo sempre attivo conviene un servizio systemd (nell'esempio sopra si chiama `spesa`)
con questa riga come `ExecStart`.

### 4. Verificare

Sul Pi:

```sh
systemctl is-active spesa                                     # active
curl -s -o /dev/null -w "%{http_code}\n" http://127.0.0.1:9080/spesa2     # 200
curl -s http://127.0.0.1:9080/spesa | grep -o 'href="/pkg/spesa.wasm"'   # NON spesa_bg.wasm
curl -s http://127.0.0.1:9080/spesa | grep -o 'SpesaApp - v <!>[^<]*'   # versione nuova
sudo journalctl -u spesa -n 20 --no-pager
```

Dal telefono basta ricaricare la pagina: il server manda `Cache-Control: no-cache`, quindi il
browser controlla ogni volta se i file sono cambiati (se no riceve un "304 Not Modified" vuoto,
senza riscaricare il WASM).

### Tornare indietro

```sh
cd ~/spesa-rs
cp backup/spesa-prima-<data> spesa.new && mv spesa.new spesa
rm -rf site && cp -r backup/site-prima-<data> site
sudo systemctl restart spesa
```

## Backup dei database

`tools/backup-db.sh` (sul Pi: `~/spesa-rs/backup-db.sh`, aggiornato da `tools/deploy-rpi.sh`)
fa una copia coerente di ogni database con `sqlite3 .backup`, ne controlla l'integrità e la
comprime in `~/spesa-rs/db-backup/NOME-AAAAMMGG-HHMM.db.gz`. Tiene 14 giorni in locale e, con
[rclone](https://rclone.org), copia tutto su Google Drive, dove tiene 90 giorni. Le opzioni sono
descritte all'inizio dello script. A ogni esecuzione scrive l'esito in
`~/spesa-rs/db-backup.status`, che il server controlla con `--backup-status` (vedi "Telegram e
controllo dei backup").

`rclone` è un unico file eseguibile: `tools/deploy-rpi.sh` lo installa in `~/spesa-rs/bin` se
manca. Il collegamento a Google Drive va fatto una volta a mano, dal Mac (si apre il login Google
nel browser del Mac, il tunnel ssh porta la risposta al Pi):

```sh
ssh -L 53682:127.0.0.1:53682 <utente>@<host> \
  '~/spesa-rs/bin/rclone config create gdrive drive scope=drive.file'
```

Con `scope=drive.file` rclone vede solo i file che crea lui. Poi, nel crontab del Pi
(`crontab -e`), un backup ogni notte:

```sh
30 3 * * * REMOTE=gdrive:SpesaApp-backup RCLONE=$HOME/spesa-rs/bin/rclone $HOME/spesa-rs/backup-db.sh Spesa=<cartella-dati>/database.db >> $HOME/spesa-rs/db-backup.log 2>&1
```

**Ripristino**: `tools/restore-db.sh` (sul Pi: `~/spesa-rs/restore-db.sh`, aggiornato come
gli altri script).

```sh
~/spesa-rs/restore-db.sh --list Spesa          # i backup disponibili, in locale e su Drive
~/spesa-rs/restore-db.sh --test                # prova: scarica l'ultimo backup da Drive e lo controlla
~/spesa-rs/restore-db.sh Spesa                 # ripristina il più recente (chiede conferma)
~/spesa-rs/restore-db.sh Spesa 20261201-0330   # ripristina quello indicato
```

Il ripristino controlla il backup (integrità, tabelle), mostra cosa contiene accanto al database in
uso e chiede conferma. Poi ferma il servizio, salva il database attuale in
`~/spesa-rs/backup/db-NOME-prima-<ora>.db`, mette il backup al suo posto (cancellando `-wal` e
`-shm`), riavvia e controlla che il servizio risponda; se non risponde rimette il database di
prima. Nel frattempo l'aggiornamento automatico aspetta. **Si perdono le modifiche fatte dopo il
backup.**

**Prova di ripristino settimanale**: nel crontab del Pi, dopo il backup della domenica. Scarica
l'ultimo backup di ogni database da Drive, lo controlla (anche che non abbia più di 48 ore) e
scrive l'esito in `db-restore-test.status`, che il server mostra in cima all'app (e su Telegram)
se qualcosa non va, per esempio se l'accesso di rclone a Google Drive è scaduto:

```sh
15 4 * * 0 RCLONE=$HOME/spesa-rs/bin/rclone $HOME/spesa-rs/restore-db.sh --test --status $HOME/spesa-rs/db-restore-test.status >> $HOME/spesa-rs/db-restore-test.log 2>&1
```

## Differenze rispetto all'originale

- **Interfaccia**: un solo insieme di componenti al posto dei due template quasi identici.
  Il CSS è un solo file, i colori per gruppo sono calcolati in Rust (prima c'erano 21 classi CSS).
- **Autocompletamento** scritto in Rust, usabile con tastiera, mouse e touch.
  I suggerimenti per i prodotti mostrano anche l'area (es. `Freddi`).
- **Nessun ricaricamento di pagina**: aggiungere, prendere e cambiare area aggiornano la pagina
  sul posto, e il passaggio tra le due pagine avviene nel browser.
- Al posto del numero di categoria c'è l'area, scelta per nome.
- I nomi dei prodotti vengono normalizzati anche quando li rinomini (apostrofi tipografici, spazi
  iniziali e finali).
- La tabella `history` viene creata automaticamente e conserva gli ultimi 400 giorni (prima: le
  ultime 100 voci), per conoscere anche le abitudini mensili. All'avvio il server le aggiunge la colonna `taken_at` (ora in cui il
  prodotto è stato tolto), riempita da un trigger SQLite: funziona anche con l'app Python.
  Le voci registrate prima non hanno l'ora.
- Tra un'area e l'altra c'è uno spazio (nel template Jinja originale non funzionava).
- Le icone PNG sono sostituite da SVG generati in Rust (`src/icons.rs`).
- Rimossi l'endpoint `/autocomplete` (non era usato dalle pagine) e il bundle JS di Bootstrap
  (non serviva).
- **Aggiornamento automatico** delle pagine quando il database cambia (vedi sopra).
- `/` reindirizza a `/spesa`.
