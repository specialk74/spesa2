#!/usr/bin/env bash
# Deploy di SpesaApp sul Raspberry Pi: prende la versione (release di GitHub o
# compilazione sul Mac), fa il backup, copia, sostituisce, riavvia e verifica.
# La procedura è descritta in README.md ("Deploy sul Raspberry Pi").
#
# Uso: tools/deploy-rpi.sh [--release VERSIONE | --local [--no-build]] [--css]
#   (nessuna opzione)  l'ultima release di GitHub (creata dalla pipeline a ogni push su
#                      main): deve essere quella del tuo ultimo commit
#   --release 0.5.1    quella release (anche per tornare a una versione precedente)
#   --local            compila sul Mac, come prima della pipeline (anche modifiche non committate)
#   --no-build         con --local: usa quello che è già compilato in target/
#   --css              solo il frontend `site` (es. modifiche a style/main.css): niente riavvio
#
# Configurazione: deploy.env nella cartella del progetto (escluso da git),
# vedi deploy.env.example.

set -euo pipefail

cd "$(dirname "$0")/.."

usage() { sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit "${1:-0}"; }

CSS_ONLY=0 BUILD=1 LOCAL=0 RELEASE=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --css) CSS_ONLY=1 ;;
        --local) LOCAL=1 ;;
        --no-build) BUILD=0 ;;
        --release)
            [[ $# -ge 2 ]] || { echo "--release vuole una versione, es. --release 0.5.1" >&2; exit 1; }
            RELEASE=${2#v}; shift ;;
        -h|--help) usage ;;
        *) echo "Opzione sconosciuta: $1" >&2; usage 1 ;;
    esac
    shift
done
if [[ $LOCAL == 1 && -n $RELEASE ]]; then
    echo "--local e --release non vanno insieme" >&2; exit 1
fi
if [[ $LOCAL == 0 && $BUILD == 0 ]]; then
    echo "--no-build vale solo con --local" >&2; exit 1
fi

[[ -f deploy.env ]] || { echo "Manca deploy.env: copia deploy.env.example e completalo" >&2; exit 1; }
# shellcheck source=/dev/null
source deploy.env
: "${PI_HOST:?manca in deploy.env}" "${PI_SERVICES:?manca in deploy.env}" "${PI_PORTS:?manca in deploy.env}"
PI_DIR=${PI_DIR:-spesa-rs}
# deploy backups of the program and of `site` kept on the Pi (older ones are removed
# after a successful deploy; any version can be reinstalled with --release)
KEEP_BACKUPS=${KEEP_BACKUPS:-3}
BUILDER=${BUILDER:-zigbuild}
# owner/repo on GitHub, for the releases: from deploy.env or from the `origin` remote
GITHUB_REPO=${GITHUB_REPO:-$(git remote get-url origin | sed -E 's#^.*github\.com[:/]##; s#\.git$##')}

TARGET=armv7-unknown-linux-musleabihf
STAMP=$(date +%Y%m%d-%H%M%S)

# at the end, also on errors: the downloaded release, the "deploy in progress" marker
work="" MARKED=0
cleanup() {
    [[ -n $work ]] && rm -rf "$work"
    if [[ $MARKED == 1 ]]; then remote "$PI_DIR" <<<'rm -f "$1/.deploy-in-corso"' || true; fi
}
trap cleanup EXIT

step() { printf '\n\033[1m==> %s\033[0m\n' "$*"; }
# Runs the script read from stdin on the Pi with the given arguments. ssh joins its
# arguments into one command line, so each one is quoted (e.g. "spesa spesa2").
remote() {
    ssh -o BatchMode=yes "$PI_HOST" "bash -s -- $(printf '%q ' "$@")" 2> >(grep -v '^\*\*' >&2)
}

# --- 1. La versione da installare ---------------------------------------------
# What goes on the Pi: the server binary, the frontend and the backup script.
if [[ $LOCAL == 1 ]]; then
    # same version as GitHub Actions (see tools/version.sh), shown in the navbar
    VERSION=$(tools/version.sh)
    export SPESA_VERSION=$VERSION
    SPESA_BIN=target/$TARGET/release/spesa
    SITE=target/site
    BACKUP_SH=tools/backup-db.sh
    if [[ -n $(git status --porcelain) ]]; then
        echo "Attenzione: ci sono modifiche non committate, vanno sul Pi così come sono."
    fi
    if [[ $BUILD == 1 ]]; then
        step "Compilo il frontend (cargo leptos build --release), versione $VERSION"
        cargo leptos build --release
        if [[ $CSS_ONLY == 0 ]]; then
            step "Compilo per il Pi ($BUILDER, $TARGET)"
            case "$BUILDER" in
                zigbuild) cargo zigbuild --release --features ssr --bins --target "$TARGET" ;;
                cross) cross build --release --features ssr --bins --target "$TARGET" ;;
                *) echo "BUILDER sconosciuto: $BUILDER (zigbuild o cross)" >&2; exit 1 ;;
            esac
        fi
    fi
else
    api=https://api.github.com/repos/$GITHUB_REPO/releases
    if [[ -n $RELEASE ]]; then
        info=$(curl -fsS "$api/tags/v$RELEASE") || { echo "Release v$RELEASE non trovata su $GITHUB_REPO" >&2; exit 1; }
    else
        info=$(curl -fsS "$api/latest") || { echo "Nessuna release su $GITHUB_REPO" >&2; exit 1; }
    fi
    VERSION=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["tag_name"].lstrip("v"))' <<<"$info")
    commit=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["target_commitish"])' <<<"$info")
    head=$(git rev-parse HEAD)
    # without --release, the latest release must be the last commit: otherwise it was
    # not pushed yet, or the pipeline is still running, and an older version would go
    if [[ -z $RELEASE && $commit != "$head" ]]; then
        echo "L'ultima release (v$VERSION, commit ${commit:0:7}) non è il tuo ultimo commit (${head:0:7})." >&2
        echo "Hai fatto push? La pipeline ha finito? https://github.com/$GITHUB_REPO/actions" >&2
        echo "Per installare comunque v$VERSION: --release $VERSION; per compilare sul Mac: --local" >&2
        exit 1
    fi
    pkg=spesa-$VERSION-$TARGET
    work=$(mktemp -d) # removed by cleanup
    step "Scarico la release v$VERSION (commit ${commit:0:7}) da GitHub"
    for f in "$pkg.tar.gz" "$pkg.tar.gz.sha256"; do
        curl -fsSL -o "$work/$f" "https://github.com/$GITHUB_REPO/releases/download/v$VERSION/$f"
    done
    (cd "$work" && shasum -a 256 -c "$pkg.tar.gz.sha256" >/dev/null) \
        || { echo "Checksum del pacchetto sbagliato: non lo installo" >&2; exit 1; }
    tar -C "$work" -xzf "$work/$pkg.tar.gz"
    echo "  $pkg.tar.gz: checksum ok"
    SPESA_BIN=$work/$pkg/spesa
    SITE=$work/$pkg/site
    BACKUP_SH=$work/$pkg/tools/backup-db.sh
fi

[[ -f $SITE/pkg/spesa.wasm ]] || { echo "Manca $SITE/pkg/spesa.wasm" >&2; exit 1; }
[[ -f $BACKUP_SH ]] || { echo "Manca $BACKUP_SH" >&2; exit 1; }
if [[ $CSS_ONLY == 0 ]]; then
    [[ -f $SPESA_BIN ]] || { echo "Manca $SPESA_BIN" >&2; exit 1; }
    if ! grep -aqF "$VERSION" "$SPESA_BIN"; then
        echo "$SPESA_BIN non contiene la versione $VERSION: è vecchio? (togli --no-build)" >&2; exit 1
    fi
fi

# --css replaces only `site`, WASM included: it must match the server already on
# the Pi (the page and the WASM must be the same version, or the page locks up)
if [[ $CSS_ONLY == 1 ]]; then
    port=${PI_PORTS%% *}
    running=$(remote "$port" <<<'curl -s "http://127.0.0.1:$1/spesa" | sed -n "s/.*SpesaApp - v <!>\([^<]*\)<.*/\1/p" | head -1')
    if [[ $running != "$VERSION" ]]; then
        echo "Sul Pi gira la versione ${running:-?}, il frontend da installare è la $VERSION:" >&2
        echo "con --css devono essere uguali. Fai il deploy completo (senza --css)." >&2
        exit 1
    fi
fi

# --- 1b. Backup dei database: script e rclone ---------------------------------
# tools/backup-db.sh è lanciato da cron sul Pi; rclone (un solo file eseguibile)
# lo copia su Google Drive. rclone si installa solo se manca: la configurazione
# di Google Drive (rclone config) resta da fare a mano, vedi README.
# meanwhile the automatic update (install-release.sh --auto, cron) waits
remote "$PI_DIR" <<<'touch "$1/.deploy-in-corso"'
MARKED=1

step "Script di backup dei database e di aggiornamento automatico, rclone ($PI_DIR/bin)"
scp -q -o BatchMode=yes "$BACKUP_SH" "$PI_HOST:$PI_DIR/backup-db.sh.new"
scp -q -o BatchMode=yes tools/install-release.sh tools/prune-backups.sh tools/restore-db.sh "$PI_HOST:$PI_DIR/"
remote "$PI_DIR" <<'EOF'
set -euo pipefail
cd "$1"; chmod 755 backup-db.sh.new install-release.sh prune-backups.sh restore-db.sh && mv backup-db.sh.new backup-db.sh
echo "  backup-db.sh, install-release.sh, prune-backups.sh e restore-db.sh aggiornati"
EOF
if remote "$PI_DIR" <<<'test -x "$1/bin/rclone"'; then
    echo "  rclone già installato"
else
    tmp=$(mktemp -d)
    rv=$(curl -fsSL https://downloads.rclone.org/version.txt | awk '{print $2}')
    zip=rclone-$rv-linux-arm-v7.zip
    echo "  scarico rclone $rv (linux-arm-v7)"
    curl -fsSL -o "$tmp/$zip" "https://downloads.rclone.org/$rv/$zip"
    curl -fsSL -o "$tmp/SHA256SUMS" "https://downloads.rclone.org/$rv/SHA256SUMS"
    (cd "$tmp" && grep " $zip\$" SHA256SUMS | shasum -a 256 -c - >/dev/null) \
        || { echo "Checksum di rclone sbagliato" >&2; rm -rf "$tmp"; exit 1; }
    unzip -q -j "$tmp/$zip" '*/rclone' -d "$tmp"
    remote "$PI_DIR" <<<'mkdir -p "$1/bin"'
    scp -q -o BatchMode=yes "$tmp/rclone" "$PI_HOST:$PI_DIR/bin/rclone.new"
    remote "$PI_DIR" <<<'cd "$1/bin" && chmod 755 rclone.new && mv rclone.new rclone && ./rclone version | head -1'
    rm -rf "$tmp"
fi

# --- 2. Backup sul Pi ---------------------------------------------------------
step "Backup sul Pi ($PI_HOST:$PI_DIR/backup, *-prima-$STAMP)"
remote "$PI_DIR" "$STAMP" "$CSS_ONLY" <<'EOF'
set -euo pipefail
cd "$1"; mkdir -p backup
cp -rp site "backup/site-prima-$2"
test -f "backup/site-prima-$2/pkg/spesa.wasm"
echo "  backup/site-prima-$2"
if [[ $3 == 0 ]]; then
    cp -p spesa "backup/spesa-prima-$2" && test -f "backup/spesa-prima-$2"
    echo "  backup/spesa-prima-$2"
fi
rm -rf site.new spesa.new
EOF

# --- 3. Copia con nomi temporanei ---------------------------------------------
step "Copio i file nuovi (*.new)"
scp -q -o BatchMode=yes -r "$SITE" "$PI_HOST:$PI_DIR/site.new"
[[ $CSS_ONLY == 1 ]] || scp -q -o BatchMode=yes "$SPESA_BIN" "$PI_HOST:$PI_DIR/spesa.new"
# Write the copied files to the SD card now. Otherwise the kernel does it ~30 s
# later, while the app is in use: on the Pi's SD card that makes every fsync slow
# for tens of seconds, and SQLite commits wait so long the app says
# "database is locked".
step "Scrivo i file sulla scheda SD (sync)"
remote <<<'sync'
echo "  fatto"

# --- 4. Sostituzione e riavvio ------------------------------------------------
step "Sostituisco i file$([[ $CSS_ONLY == 1 ]] && echo '' || echo " e riavvio: $PI_SERVICES")"
remote "$PI_DIR" "$CSS_ONLY" "$PI_SERVICES" "$PI_PORTS" <<'EOF'
set -euo pipefail
cd "$1"
test -f site.new/pkg/spesa.wasm
[[ $2 == 1 ]] || { test -s spesa.new && mv spesa.new spesa; }
mv site site.old && mv site.new site && rm -rf site.old
if [[ $2 == 0 ]]; then
    # shellcheck disable=SC2086
    sudo -n systemctl restart $3
    # until they answer (max 60 s): after a copy the SD card can be slow, and the
    # server opens the database before listening
    start=$SECONDS; sleep 1
    for p in $4; do
        until curl -s -m 5 -o /dev/null "http://127.0.0.1:$p/spesa"; do
            (( SECONDS - start < 60 )) || { echo "  $p non risponde dopo 60 s"; break; }
            sleep 1
        done
    done
    echo "  i servizi rispondono dopo $(( SECONDS - start )) s"
fi
EOF

# --- 5. Verifica --------------------------------------------------------------
step "Verifico"
CSS_MD5=$(md5 -q "$SITE/pkg/spesa.css" 2>/dev/null || md5sum "$SITE/pkg/spesa.css" | cut -d' ' -f1)
if remote "$PI_SERVICES" "$PI_PORTS" "$VERSION" "$CSS_MD5" <<'EOF'
ok=1
fail() { echo "  ERRORE: $*"; ok=0; }
for s in $1; do
    state=$(systemctl is-active "$s" || true)
    [[ $state == active ]] && echo "  servizio $s: attivo" || fail "servizio $s: $state"
done
for p in $2; do
    u=http://127.0.0.1:$p
    for page in spesa spesa2; do
        code=$(curl -s -o /dev/null -w '%{http_code}' "$u/$page")
        [[ $code == 200 ]] || fail "$p/$page risponde $code"
    done
    html=$(curl -s "$u/spesa")
    grep -q 'href="/pkg/spesa.wasm"' <<<"$html" || fail "$p: la pagina non chiede /pkg/spesa.wasm (LEPTOS_OUTPUT_NAME?)"
    grep -q "SpesaApp - v <!>$3<" <<<"$html" || fail "$p: la barra non mostra la versione $3"
    [[ $(curl -s "$u/pkg/spesa.css" | md5sum | cut -d' ' -f1) == "$4" ]] || fail "$p: spesa.css diverso da quello compilato"
    lm=$(curl -sI "$u/pkg/spesa.wasm" | tr -d '\r' | sed -n 's/^[Ll]ast-[Mm]odified: //p')
    code=$(curl -s -o /dev/null -w '%{http_code}' -H "If-Modified-Since: $lm" "$u/pkg/spesa.wasm")
    [[ $code == 304 ]] || fail "$p: il WASM in cache non risponde 304 ($code)"
    [[ $ok == 1 ]] && echo "  porta $p: pagine 200, spesa.wasm, v $3, CSS aggiornato, 304"
done
[[ $ok == 1 ]]
EOF
then
    # only now, with the new version working: keep the last KEEP_BACKUPS backups
    step "Pulizia: tengo gli ultimi $KEEP_BACKUPS backup di programma e frontend"
    remote "$PI_DIR" "$KEEP_BACKUPS" < tools/prune-backups.sh
    step "Fatto: v$VERSION sul Pi. Dal telefono basta ricaricare la pagina."
else
    step "Verifica FALLITA. Per tornare indietro, sul Pi:"
    echo "  cd $PI_DIR"
    [[ $CSS_ONLY == 1 ]] || echo "  cp backup/spesa-prima-$STAMP spesa.new && mv spesa.new spesa"
    echo "  rm -rf site && cp -r backup/site-prima-$STAMP site"
    [[ $CSS_ONLY == 1 ]] || echo "  sudo systemctl restart $PI_SERVICES"
    exit 1
fi
