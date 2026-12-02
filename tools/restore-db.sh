#!/usr/bin/env bash
# Ripristino dei database di SpesaApp dai backup di backup-db.sh, sul Raspberry Pi.
#
# Uso: ~/spesa-rs/restore-db.sh --list [NOME]
#      ~/spesa-rs/restore-db.sh --test [--status FILE] [NOME...]
#      ~/spesa-rs/restore-db.sh NOME [AAAAMMGG-HHMM] [--yes]
#
#   --list   elenca i backup disponibili (in locale e su Google Drive)
#   --test   prova di ripristino, senza toccare niente: scarica da Google Drive
#            l'ultimo backup di ogni database indicato (default: Spesa), lo
#            scompatta, lo controlla e lo confronta con il database in uso; un
#            backup su Drive più vecchio di $MAX_AGE_HOURS ore è un errore. Con
#            --status scrive l'esito in FILE (come backup-db.sh): il server lo
#            mostra in cima all'app se la prova fallisce o non gira più (cron
#            settimanale, vedi README)
#   NOME     ripristina quel database (es. Spesa) dal backup indicato
#            (default: il più recente), preso dalla copia locale se c'è,
#            altrimenti da Google Drive. Chiede conferma (salvo --yes); poi:
#            ferma il servizio, salva il database attuale in
#            ~/spesa-rs/backup/db-NOME-prima-<ora>.db, mette il backup al suo
#            posto, riavvia il servizio e controlla che risponda.
#            Se qualcosa va storto rimette il database di prima.
#
# NOME è il nome usato da backup-db.sh (es. Spesa): il database è
# $DATA_ROOT/NOME/database.db e il servizio systemd è "nome" in minuscolo.
#
# Variabili (tutte facoltative):
#   BACKUP_DIR  copie locali               (default: ~/spesa-rs/db-backup)
#   REMOTE      remote rclone dei backup   (default: gdrive:SpesaApp-backup)
#   RCLONE      programma rclone           (default: ~/spesa-rs/bin/rclone)
#   DATA_ROOT   cartella dei database      (default: /home/pi)
#   SAFETY_DIR  dove salvare il db attuale (default: ~/spesa-rs/backup)
#   MAX_AGE_HOURS  età massima dell'ultimo backup su Drive per --test (default: 48)

set -euo pipefail

DIR=$HOME/spesa-rs
BACKUP_DIR=${BACKUP_DIR:-$DIR/db-backup}
REMOTE=${REMOTE:-gdrive:SpesaApp-backup}
RCLONE=${RCLONE:-$DIR/bin/rclone}
DATA_ROOT=${DATA_ROOT:-/home/pi}
SAFETY_DIR=${SAFETY_DIR:-$DIR/backup}
MAX_AGE_HOURS=${MAX_AGE_HOURS:-48}
DEPLOY_MARK=$DIR/.deploy-in-corso

usage() { sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//'; exit 1; }
die() { echo "ERRORE: $*" >&2; exit 1; }

work=$(mktemp -d)
cleanup() { rm -rf "$work"; }
trap cleanup EXIT

# Backups of NAME (file names, oldest first): local, remote, or both merged.
local_backups() { find "$BACKUP_DIR" -maxdepth 1 -name "$1-*.db.gz" -printf '%f\n' 2>/dev/null | sort; }
remote_backups() { "$RCLONE" lsf "$REMOTE" --include "$1-*.db.gz" 2>/dev/null | sort; }

# What a database contains, in one line (to compare a backup with the one in use).
describe() {
    sqlite3 "file:$1?mode=ro" "SELECT
        (SELECT COUNT(*) FROM spesa) || ' prodotti, ' ||
        (SELECT COUNT(*) FROM spesa WHERE toTake=1) || ' in lista, ' ||
        (SELECT COUNT(*) FROM history) || ' acquisti nello storico, ultimo ' ||
        COALESCE((SELECT datetime(MAX(taken_at), 'unixepoch', 'localtime') FROM history), 'mai')"
}

# Unpacks $1 (.db.gz) into $2 and checks it: integrity and SpesaApp's tables.
unpack_and_check() {
    gzip -dc "$1" > "$2" || die "$1: non si scompatta"
    local check
    check=$(sqlite3 "$2" "PRAGMA integrity_check;" 2>&1 || true)
    [[ $check == ok ]] || die "$(basename "$1"): database non integro: $check"
    sqlite3 "$2" "SELECT 1 FROM spesa LIMIT 1; SELECT 1 FROM history LIMIT 1;" >/dev/null 2>&1 \
        || die "$(basename "$1"): mancano le tabelle di SpesaApp"
}

# Gets backup $2 of NAME $1 into $work: the local copy if there is one,
# otherwise Google Drive. Prints the path.
fetch() {
    if [[ -f $BACKUP_DIR/$2 ]]; then
        echo "  backup preso dalla copia locale ($BACKUP_DIR)" >&2
        cp "$BACKUP_DIR/$2" "$work/$2"
    else
        echo "  backup scaricato da $REMOTE" >&2
        "$RCLONE" copyto "$REMOTE/$2" "$work/$2" || die "download di $2 da $REMOTE fallito"
    fi
    echo "$work/$2"
}

port_of() { systemctl show "$1" -p ExecStart --value | sed -n 's/.*--port \([0-9]*\).*/\1/p' | head -1; }

answers() {  # the service answers on its port
    local port=$1 i
    for i in $(seq 1 20); do
        curl -fs -o /dev/null "http://127.0.0.1:$port/spesa" && return 0
        sleep 1
    done
    return 1
}

# --- --list --------------------------------------------------------------------
if [[ ${1:-} == --list ]]; then
    for name in ${2:-Spesa}; do
        echo "== $name =="
        echo "In locale ($BACKUP_DIR):"
        local_backups "$name" | sed 's/^/  /'
        echo "Su $REMOTE:"
        remote_backups "$name" | sed 's/^/  /' || echo "  (remote non raggiungibile)"
    done
    exit 0
fi

# --- --test --------------------------------------------------------------------
if [[ ${1:-} == --test ]]; then
    shift
    status_file=""
    if [[ ${1:-} == --status ]]; then
        [[ -n ${2:-} ]] || usage
        status_file=$2; shift 2
    fi
    names=("$@"); [[ ${#names[@]} -gt 0 ]] || names=(Spesa)
    errors=()
    error() { echo "  ERRORE: $*"; errors+=("$name: $*"); }
    # the status file, read by the server: time, ok (1/0) and the errors
    write_status() {
        [[ -n $status_file ]] || return 0
        local ok=1 message=""
        if [[ ${#errors[@]} -gt 0 || $1 != 0 ]]; then
            ok=0
            message=$(IFS=';'; printf '%s' "${errors[*]:-errore sconosciuto}" | tr '\n' ' ')
        fi
        printf 'time=%s\nok=%s\nmessage=%s\n' "$(date +%s)" "$ok" "$message" > "$status_file.part" \
            && mv "$status_file.part" "$status_file"
    }
    trap 'code=$?; write_status $code; cleanup' EXIT
    for name in "${names[@]}"; do
        echo "== $name =="
        if ! list=$(remote_backups "$name"); then
            error "elenco dei backup su $REMOTE non riuscito (Drive non raggiungibile o accesso scaduto?)"; continue
        fi
        latest=$(tail -1 <<<"$list")
        if [[ -z $latest ]]; then
            error "nessun backup su $REMOTE"; continue
        fi
        if ! "$RCLONE" copyto "$REMOTE/$latest" "$work/$latest"; then
            error "download di $latest fallito"; continue
        fi
        if ! out=$( (unpack_and_check "$work/$latest" "$work/$name.db") 2>&1 ); then
            error "${out#ERRORE: }"; continue
        fi
        echo "  ultimo backup su Google Drive: $latest ($(du -h "$work/$latest" | cut -f1 | tr -d ' ')), integro"
        # NOME-AAAAMMGG-HHMM.db.gz: how old it is
        stamp=${latest#"$name"-}; stamp=${stamp%.db.gz}
        if taken=$(date -d "${stamp:0:8} ${stamp:9:2}:${stamp:11:2}" +%s 2>/dev/null); then
            age=$(( ($(date +%s) - taken) / 3600 ))
            if [[ $age -gt $MAX_AGE_HOURS ]]; then
                error "l'ultimo backup su Drive ha $age ore (è $latest): i nuovi non arrivano?"
            fi
        fi
        echo "  nel backup: $(describe "$work/$name.db")"
        db=$DATA_ROOT/$name/database.db
        if [[ -f $db ]]; then echo "  in uso:     $(describe "$db")"; fi
    done
    if [[ ${#errors[@]} -eq 0 ]]; then
        echo "Prova riuscita: i backup si possono ripristinare."
        exit 0
    fi
    echo "Prova NON riuscita."
    exit 1
fi

# --- ripristino ----------------------------------------------------------------
[[ $# -ge 1 && ${1:0:1} != - ]] || usage
name=$1; shift
stamp="" yes=0
for arg in "$@"; do
    case $arg in
        --yes) yes=1 ;;
        [0-9]*) stamp=$arg ;;
        *) usage ;;
    esac
done
service=$(tr '[:upper:]' '[:lower:]' <<<"$name")
db=$DATA_ROOT/$name/database.db
[[ -f $db ]] || die "$db non esiste: NOME è il nome dato a backup-db.sh (es. Spesa)?"
systemctl cat "$service" >/dev/null 2>&1 || die "il servizio $service non esiste"
port=$(port_of "$service")
[[ -n $port ]] || die "porta del servizio $service non trovata"

if [[ -n $stamp ]]; then
    file=$name-$stamp.db.gz
    { local_backups "$name"; remote_backups "$name"; } | grep -qxF "$file" \
        || die "nessun backup $file (vedi --list $name)"
else
    file=$({ local_backups "$name"; remote_backups "$name"; } | sort -u | tail -1)
    [[ -n $file ]] || die "nessun backup di $name"
fi

echo "Ripristino di $name ($db) dal backup $file"
gz=$(fetch "$name" "$file")
unpack_and_check "$gz" "$work/restored.db"
echo "  nel backup: $(describe "$work/restored.db")"
echo "  in uso:     $(describe "$db")"
echo "Il database in uso viene salvato prima di essere sostituito."
if [[ $yes == 0 ]]; then
    read -r -p "Ripristino $name dal backup $file? [s/N] " ok || ok=""
    [[ $ok == [sS] ]] || { echo "Annullato."; exit 1; }
fi

# the automatic update must not restart the services meanwhile
mark_set=0
if [[ ! -e $DEPLOY_MARK ]]; then touch "$DEPLOY_MARK"; mark_set=1; fi
trap 'cleanup; [[ $mark_set == 1 ]] && rm -f "$DEPLOY_MARK"' EXIT

sudo -n systemctl stop "$service"
mkdir -p "$SAFETY_DIR"
safety=$SAFETY_DIR/db-$name-prima-$(date +%Y%m%d-%H%M%S).db
# .backup includes what is still in the -wal file
if ! sqlite3 "$db" ".backup '$safety'" || [[ ! -s $safety ]]; then
    sudo -n systemctl start "$service"
    die "non riesco a salvare il database attuale: non ripristino niente"
fi
echo "  database attuale salvato in $safety"

put() {  # puts database $1 in place of $db
    cp "$1" "$db.part" && mv "$db.part" "$db" && rm -f "$db-wal" "$db-shm" && sync
}
put "$work/restored.db"
sudo -n systemctl start "$service"
if systemctl is-active -q "$service" && answers "$port"; then
    echo "Fatto: $name ripristinato dal backup $file, il servizio $service risponde."
    echo "Per tornare indietro: sostituisci $db con $safety (servizio fermo)."
else
    echo "Il servizio $service non risponde dopo il ripristino: rimetto il database di prima." >&2
    sudo -n systemctl stop "$service"
    put "$safety"
    sudo -n systemctl start "$service"
    answers "$port" && die "ripristino annullato, $name è tornato com'era" \
        || die "ripristino annullato, ma $service non risponde nemmeno così: controlla journalctl -u $service"
fi
