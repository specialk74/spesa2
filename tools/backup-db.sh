#!/usr/bin/env bash
# Backup dei database di SpesaApp, pensato per cron sul Raspberry Pi.
#
# Uso: backup-db.sh NOME=percorso/database.db [NOME=...]
#   es. backup-db.sh Spesa=/home/pi/Spesa/database.db Spesa2=/home/pi/Spesa2/database.db
#
# Per ogni database:
#   1. copia coerente con `sqlite3 .backup` (sicura anche mentre il server scrive)
#   2. controllo con `PRAGMA integrity_check`
#   3. compressione: $BACKUP_DIR/NOME-AAAAMMGG-HHMM.db.gz
# Poi cancella le copie locali più vecchie di $KEEP_DAYS giorni e, se $REMOTE è
# impostato, copia la cartella su quel remote di rclone (es. Google Drive) e lì
# cancella le copie più vecchie di $REMOTE_KEEP_DAYS giorni.
#
# Variabili (tutte facoltative):
#   BACKUP_DIR        cartella locale delle copie   (default: ~/spesa-rs/db-backup)
#   KEEP_DAYS         giorni da tenere in locale    (default: 14)
#   REMOTE            remote rclone, es. gdrive:SpesaApp-backup (default: nessuno)
#   REMOTE_KEEP_DAYS  giorni da tenere sul remote   (default: 90)
#   RCLONE            programma rclone              (default: rclone)
#   STATUS_FILE       esito dell'ultima esecuzione, letto dal server con
#                     --backup-status (default: $BACKUP_DIR.status)
#
# Esce con errore se anche un solo passo fallisce, così cron lo segnala nel log.

set -euo pipefail

BACKUP_DIR=${BACKUP_DIR:-$HOME/spesa-rs/db-backup}
KEEP_DAYS=${KEEP_DAYS:-14}
REMOTE=${REMOTE:-}
REMOTE_KEEP_DAYS=${REMOTE_KEEP_DAYS:-90}
RCLONE=${RCLONE:-rclone}
STATUS_FILE=${STATUS_FILE:-$BACKUP_DIR.status}

[[ $# -gt 0 ]] || { sed -n '2,5p' "$0" | sed 's/^# \{0,1\}//'; exit 1; }

errors=()
log() { echo "$(date '+%Y-%m-%d %H:%M:%S') $*"; }
fail() { log "ERRORE: $*"; errors+=("$*"); status=1; }

# The server (--backup-status) reads this file: time, ok (1/0) and the errors.
# $1 is the exit code: an unexpected error (set -e) is a failure too.
write_status() {
    local ok=1 message=""
    if [[ $status != 0 || $1 != 0 ]]; then
        ok=0
        message=$(IFS=';'; printf '%s' "${errors[*]:-errore sconosciuto}" | tr '\n' ' ')
    fi
    printf 'time=%s\nok=%s\nmessage=%s\n' "$(date +%s)" "$ok" "$message" > "$STATUS_FILE.part" \
        && mv "$STATUS_FILE.part" "$STATUS_FILE"
}

status=0
trap 'write_status $?' EXIT
mkdir -p "$BACKUP_DIR"
stamp=$(date +%Y%m%d-%H%M)

for arg in "$@"; do
    name=${arg%%=*} db=${arg#*=}
    if [[ $name == "$arg" || -z $name || ! -f $db ]]; then
        fail "'$arg' non è NOME=database esistente"; continue
    fi
    tmp="$BACKUP_DIR/.$name-$stamp.db"
    out="$BACKUP_DIR/$name-$stamp.db.gz"
    rm -f "$tmp"
    if ! sqlite3 "$db" ".backup '$tmp'"; then
        fail "copia di $db fallita"; rm -f "$tmp"; continue
    fi
    check=$(sqlite3 "$tmp" "PRAGMA integrity_check;" 2>&1 || true)
    if [[ $check != ok ]]; then
        fail "la copia di $db non è integra: $check"; rm -f "$tmp"; continue
    fi
    gzip -c "$tmp" > "$out.part" && mv "$out.part" "$out"
    rm -f "$tmp"
    log "ok: $out ($(du -h "$out" | cut -f1 | tr -d ' '))"
done

old=$(find "$BACKUP_DIR" -maxdepth 1 -name '*.db.gz' -mtime +"$KEEP_DAYS" -print -delete | wc -l | tr -d ' ')
[[ $old -eq 0 ]] || log "cancellate $old copie locali più vecchie di $KEEP_DAYS giorni"

if [[ -n $REMOTE ]]; then
    if "$RCLONE" copy "$BACKUP_DIR" "$REMOTE" --include '*.db.gz'; then
        log "copiato su $REMOTE"
        "$RCLONE" delete "$REMOTE" --include '*.db.gz' --min-age "${REMOTE_KEEP_DAYS}d" \
            || fail "pulizia di $REMOTE fallita"
    else
        fail "copia su $REMOTE fallita (le copie locali ci sono)"
    fi
fi

exit $status
