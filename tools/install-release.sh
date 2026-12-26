#!/usr/bin/env bash
# Runs ON the Raspberry Pi: installs a SpesaApp release from GitHub (made by the
# pipeline at every push on main), verifies it and, if anything is wrong, goes
# back to the previous version by itself.
#
# Uso: ~/spesa-rs/install-release.sh [--auto | --release VERSIONE]
#   --auto           da cron: installa l'ultima release solo se è più nuova di quella
#                    in funzione (e non è già fallita); se non c'è niente da fare, tace
#   --release 0.5.7  quella release (anche più vecchia: per tornare indietro)
#   (nessuna)        l'ultima release, anche se è già installata
#
# Configurazione: update.env accanto a questo script (vedi README, "Aggiornamento
# automatico"). The release package brings the newer copies of this script, of
# prune-backups.sh, backup-db.sh and restore-db.sh: they replace these after a good install.

set -euo pipefail

DIR=$(cd "$(dirname "$0")" && pwd) # ~/spesa-rs
AUTO=0 RELEASE=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --auto) AUTO=1 ;;
        --release) RELEASE=${2#v}; shift ;;
        *) echo "Opzione sconosciuta: $1" >&2; exit 1 ;;
    esac
    shift
done

# shellcheck source=/dev/null
source "$DIR/update.env"
: "${GITHUB_REPO:?manca in update.env}" "${PI_SERVICES:?manca in update.env}" "${PI_PORTS:?manca in update.env}"
KEEP_BACKUPS=${KEEP_BACKUPS:-3}
NOTIFY_SUCCESS=${NOTIFY_SUCCESS:-0}
# for tests only: another GitHub (a fake one) and another way to restart
GITHUB_API=${GITHUB_API:-https://api.github.com}
GITHUB_DOWNLOAD=${GITHUB_DOWNLOAD:-https://github.com}
# Token GitHub facoltativo, di sola lettura, comune a tutte le app del Pi: le API di GitHub
# senza token concedono 60 richieste l'ora per indirizzo, e gli script delle app (ogni 5
# minuti) le esaurivano. Con il token sono 5000. Senza token, o se GitHub lo rifiuta, la
# richiesta riparte anonima come prima.
GITHUB_TOKEN_FILE=${GITHUB_TOKEN_FILE:-$HOME/.config/github-token}
GITHUB_TOKEN=$([[ -r $GITHUB_TOKEN_FILE ]] && tr -d ' \r\n' < "$GITHUB_TOKEN_FILE" || true)
# curl verso le API di GitHub; il token passa da un file descriptor, non dagli argomenti
# (che sul Pi chiunque vede con ps)
gh_api() {
    if [[ -n $GITHUB_TOKEN ]] && curl -H @<(printf 'Authorization: Bearer %s\n' "$GITHUB_TOKEN") "$@"; then
        return 0
    fi
    curl "$@"
}
RESTART=${RESTART:-"sudo -n systemctl restart $PI_SERVICES"}
TARGET=armv7-unknown-linux-musleabihf
FAILED_FILE=$DIR/.release-fallita

log() { echo "$(date '+%Y-%m-%d %H:%M:%S') $*"; }

# Telegram, with the bot of the app (TELEGRAM_CONFIG: its config.ini)
telegram() {
    [[ -n ${TELEGRAM_CONFIG:-} && -f $TELEGRAM_CONFIG ]] || return 0
    local token chat
    token=$(sed -n 's/^ *TELEGRAM_TOKEN *[=:] *//p' "$TELEGRAM_CONFIG" | head -1 | tr -d '\r ')
    chat=$(sed -n 's/^ *TELEGRAM_CHAT_ID *[=:] *//p' "$TELEGRAM_CONFIG" | head -1 | tr -d '\r ')
    [[ -n $token && -n $chat ]] || return 0
    curl -s -m 20 -o /dev/null "https://api.telegram.org/bot$token/sendMessage" \
        --data-urlencode "chat_id=$chat" --data-urlencode "text=$1" || true
}

# one at a time (cron every 5 minutes, or a deploy by hand meanwhile)
exec 9>"$DIR/.install-release.lock"
if ! flock -n 9; then
    [[ $AUTO == 1 ]] && exit 0
    echo "Un altro aggiornamento è in corso" >&2; exit 1
fi

# a deploy by hand (tools/deploy-rpi.sh) is in progress: next time (a marker
# older than 30 minutes is from a deploy that stopped halfway, and is ignored)
if [[ $AUTO == 1 && -n $(find "$DIR/.deploy-in-corso" -mmin -30 2>/dev/null) ]]; then
    exit 0
fi

port=${PI_PORTS%% *}
running=$(curl -s -m 10 "http://127.0.0.1:$port/spesa" | sed -n 's/.*SpesaApp - v <!>\([^<]*\)<.*/\1/p' | head -1)

# --- which release ------------------------------------------------------------
api=$GITHUB_API/repos/$GITHUB_REPO/releases
if [[ -n $RELEASE ]]; then
    info=$(gh_api -fsS -m 30 "$api/tags/v$RELEASE") || { log "release v$RELEASE non trovata"; exit 1; }
else
    info=$(gh_api -fsS -m 30 "$api/latest") || { [[ $AUTO == 1 ]] && exit 0; log "GitHub non risponde"; exit 1; }
fi
VERSION=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["tag_name"].lstrip("v"))' <<<"$info")

if [[ $AUTO == 1 ]]; then
    [[ $VERSION == "$running" ]] && exit 0
    # only newer versions (e.g. not over a newer one installed by hand with --local)
    newest=$(printf '%s\n%s\n' "$VERSION" "${running:-0}" | sort -V | tail -1)
    [[ $newest == "$VERSION" ]] || exit 0
    # a release that failed is not tried again every 5 minutes: the next one will be
    [[ -f $FAILED_FILE && $(cat "$FAILED_FILE") == "$VERSION" ]] && exit 0
fi

log "installo v$VERSION (in funzione: ${running:-?})"
pkg=spesa-$VERSION-$TARGET
work=$DIR/.release-$VERSION
rm -rf "$work"; mkdir -p "$work"
trap 'rm -rf "$work"' EXIT
for f in "$pkg.tar.gz" "$pkg.tar.gz.sha256"; do
    curl -fsSL -m 300 -o "$work/$f" "$GITHUB_DOWNLOAD/$GITHUB_REPO/releases/download/v$VERSION/$f"
done
(cd "$work" && sha256sum -c --quiet "$pkg.tar.gz.sha256") || { log "checksum sbagliato: non installo"; exit 1; }
tar -C "$work" -xzf "$work/$pkg.tar.gz"
new=$work/$pkg
grep -aqF "$VERSION" "$new/spesa" || { log "il programma non contiene la versione $VERSION"; exit 1; }
[[ -f $new/site/pkg/spesa.wasm ]] || { log "manca site/pkg/spesa.wasm"; exit 1; }

# --- backup, copy, swap, restart ----------------------------------------------
stamp=$(date +%Y%m%d-%H%M%S)
mkdir -p "$DIR/backup"
cp -p "$DIR/spesa" "$DIR/backup/spesa-prima-$stamp"
cp -rp "$DIR/site" "$DIR/backup/site-prima-$stamp"
[[ -f $DIR/backup/spesa-prima-$stamp && -f $DIR/backup/site-prima-$stamp/pkg/spesa.wasm ]]

rm -rf "$DIR/spesa.new" "$DIR/site.new"
cp "$new/spesa" "$DIR/spesa.new" && chmod 755 "$DIR/spesa.new"
cp -r "$new/site" "$DIR/site.new"
# to the SD card now, not 30 s later while the app is in use ("database is locked")
sync

# Waits until every server answers, up to $READY_TIMEOUT seconds: right after an
# install the SD card can be slow for a while, and the server opens the database
# before listening (it once took more than 4 s: v0.5.20 was rolled back for that).
READY_TIMEOUT=${READY_TIMEOUT:-60}
wait_ready() {
    local p start=$SECONDS
    sleep 1
    for p in $PI_PORTS; do
        until curl -s -m 5 -o /dev/null "http://127.0.0.1:$p/spesa"; do
            (( SECONDS - start < READY_TIMEOUT )) || { log "  $p non risponde dopo $READY_TIMEOUT s"; return 0; }
            sleep 1
        done
    done
    (( SECONDS - start <= 3 )) || log "  i servizi rispondono dopo $(( SECONDS - start )) s"
}

swap_in() { # $1 program, $2 site
    cp -p "$1" "$DIR/spesa.tmp" && mv "$DIR/spesa.tmp" "$DIR/spesa"
    rm -rf "$DIR/site.old"; mv "$DIR/site" "$DIR/site.old" && cp -rp "$2" "$DIR/site" && rm -rf "$DIR/site.old"
    bash -c "$RESTART" 9>&- # without the lock: a server started here must not keep it
    wait_ready
}
mv "$DIR/spesa.new" "$DIR/spesa"
rm -rf "$DIR/site.old"; mv "$DIR/site" "$DIR/site.old" && mv "$DIR/site.new" "$DIR/site" && rm -rf "$DIR/site.old"
bash -c "$RESTART" 9>&- # without the lock: a server started here must not keep it
wait_ready

# --- verify (same checks as tools/deploy-rpi.sh) --------------------------------
verify() { # $1 expected version, $2 md5 of spesa.css
    local ok=1 s p u code html lm
    for s in $PI_SERVICES; do
        [[ $(systemctl is-active "$s" || true) == active ]] || { log "  servizio $s non attivo"; ok=0; }
    done
    for p in $PI_PORTS; do
        u=http://127.0.0.1:$p
        for page in spesa spesa2; do
            code=$(curl -s -m 10 -o /dev/null -w '%{http_code}' "$u/$page")
            [[ $code == 200 ]] || { log "  $p/$page risponde $code"; ok=0; }
        done
        html=$(curl -s -m 10 "$u/spesa")
        grep -q 'href="/pkg/spesa.wasm"' <<<"$html" || { log "  $p: la pagina non chiede /pkg/spesa.wasm"; ok=0; }
        grep -qF "SpesaApp - v <!>$1<" <<<"$html" || { log "  $p: la barra non mostra la versione $1"; ok=0; }
        [[ $(curl -s -m 10 "$u/pkg/spesa.css" | md5sum | cut -d' ' -f1) == "$2" ]] || { log "  $p: spesa.css diverso"; ok=0; }
        lm=$(curl -sI -m 10 "$u/pkg/spesa.wasm" | tr -d '\r' | sed -n 's/^[Ll]ast-[Mm]odified: //p')
        code=$(curl -s -m 10 -o /dev/null -w '%{http_code}' -H "If-Modified-Since: $lm" "$u/pkg/spesa.wasm")
        [[ $code == 304 ]] || { log "  $p: il WASM in cache non risponde 304 ($code)"; ok=0; }
    done
    [[ $ok == 1 ]]
}

if ! verify "$VERSION" "$(md5sum "$new/site/pkg/spesa.css" | cut -d' ' -f1)"; then
    log "v$VERSION non funziona: torno alla versione precedente (${running:-?})"
    swap_in "$DIR/backup/spesa-prima-$stamp" "$DIR/backup/site-prima-$stamp"
    echo "$VERSION" > "$FAILED_FILE"
    if verify "${running:-?}" "$(md5sum "$DIR/site/pkg/spesa.css" | cut -d' ' -f1)"; then
        telegram "⚠️ SpesaApp: la versione $VERSION non funzionava sul Raspberry Pi, è tornata la ${running:-precedente}"
        log "tornato a ${running:-?}"
    else
        telegram "🚨 SpesaApp: la versione $VERSION non funziona e il ritorno alla ${running:-precedente} non è riuscito: serve un intervento"
        log "ATTENZIONE: anche il ritorno alla versione precedente non funziona"
    fi
    exit 1
fi

# --- good: the helper scripts of this release, cleanup ---------------------------
rm -f "$FAILED_FILE"
for f in backup-db.sh prune-backups.sh restore-db.sh; do
    [[ -f $new/tools/$f ]] && cp "$new/tools/$f" "$DIR/$f.new" && chmod 755 "$DIR/$f.new" && mv "$DIR/$f.new" "$DIR/$f"
done
bash "$DIR/prune-backups.sh" "$DIR" "$KEEP_BACKUPS" || log "pulizia dei backup non riuscita"
log "v$VERSION installata e verificata"
[[ $NOTIFY_SUCCESS == 1 ]] && telegram "✅ SpesaApp aggiornata alla versione $VERSION"
# this very script last: bash reads it while running, so it is replaced by a rename
if [[ -f $new/tools/install-release.sh ]]; then
    cp "$new/tools/install-release.sh" "$DIR/install-release.sh.new" && chmod 755 "$DIR/install-release.sh.new" \
        && mv "$DIR/install-release.sh.new" "$DIR/install-release.sh"
fi
exit 0
