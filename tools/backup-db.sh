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
#
# Esce con errore se anche un solo passo fallisce, così cron lo segnala nel log.

set -euo pipefail

BACKUP_DIR=${BACKUP_DIR:-$HOME/spesa-rs/db-backup}
KEEP_DAYS=${KEEP_DAYS:-14}
REMOTE=${REMOTE:-}
REMOTE_KEEP_DAYS=${REMOTE_KEEP_DAYS:-90}
RCLONE=${RCLONE:-rclone}

[[ $# -gt 0 ]] || { sed -n '2,5p' "$0" | sed 's/^# \{0,1\}//'; exit 1; }

log() { echo "$(date '+%Y-%m-%d %H:%M:%S') $*"; }

mkdir -p "$BACKUP_DIR"
stamp=$(date +%Y%m%d-%H%M)
status=0

for arg in "$@"; do
    name=${arg%%=*} db=${arg#*=}
    if [[ $name == "$arg" || -z $name || ! -f $db ]]; then
        log "ERRORE: '$arg' non è NOME=database esistente"; status=1; continue
    fi
    tmp="$BACKUP_DIR/.$name-$stamp.db"
    out="$BACKUP_DIR/$name-$stamp.db.gz"
    rm -f "$tmp"
    if ! sqlite3 "$db" ".backup '$tmp'"; then
        log "ERRORE: backup di $db fallito"; rm -f "$tmp"; status=1; continue
    fi
    check=$(sqlite3 "$tmp" "PRAGMA integrity_check;" 2>&1 || true)
    if [[ $check != ok ]]; then
        log "ERRORE: la copia di $db non è integra: $check"; rm -f "$tmp"; status=1; continue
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
            || { log "ERRORE: pulizia di $REMOTE fallita"; status=1; }
    else
        log "ERRORE: copia su $REMOTE fallita (le copie locali restano)"; status=1
    fi
fi

exit $status
