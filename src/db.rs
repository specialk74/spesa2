//! SQLite access (server only).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Row, params};
use unicode_normalization::UnicodeNormalization;

use std::collections::{BTreeMap, HashSet};

use crate::model::{DAY, LogEntry, Product, Removed, State, Suggested, is_due, usual_interval};

/// Full schema (drops and recreates the tables), used by `init_db`.
pub const CREATE_TABLES: &str = include_str!("../CreateTables.sql");

/// Non-destructive schema bootstrap, run by the server at startup.
pub const ENSURE_TABLES: &str = "
CREATE TABLE IF NOT EXISTS spesa (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	name TEXT UNIQUE NOT NULL,
	quantity INT NOT NULL,
	category INT NOT NULL,
	count INT NOT NULL,
	toTake BOOLEAN NOT NULL
);
CREATE TABLE IF NOT EXISTS history (
	id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT UNIQUE,
	spesa_id INTEGER NOT NULL,
	taken_at INTEGER
);
CREATE TABLE IF NOT EXISTS postponed (
	spesa_id INTEGER PRIMARY KEY,
	until INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS on_hold (
	spesa_id INTEGER PRIMARY KEY,
	since INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS shopping_sessions (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	closed_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS log (
	id INTEGER PRIMARY KEY AUTOINCREMENT,
	at INTEGER NOT NULL,
	product TEXT NOT NULL,
	action TEXT NOT NULL,
	source TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS log_at ON log (at);
";

/// Days the log of the list ([`log`]) is kept: older entries are deleted.
pub const LOG_DAYS: i64 = 30;

/// What happened to a product, in the log ([`log`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Put on the list (from the app, Alexa, "Tutti in lista").
    Listed,
    /// Taken (bought).
    Taken,
    /// Back on the list: "preso" undone.
    Relisted,
    /// Off the list without being bought: "in lista" undone.
    Unlisted,
    /// Deleted from the catalog.
    Deleted,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Listed => "messo in lista",
            Action::Taken => "preso",
            Action::Relisted => "rimesso in lista",
            Action::Unlisted => "tolto dalla lista",
            Action::Deleted => "eliminato",
        }
    }
}

/// Who did it, in the log ([`log`]).
pub const FROM_APP: &str = "app";
pub const FROM_ALEXA: &str = "Alexa";
pub const FROM_ALL: &str = "Tutti in lista";
pub const FROM_UNDO: &str = "Annulla";

/// Records in the log what happened to product `id` (by name, so that the entry
/// stays readable after a rename or a delete), also on the server's output, and
/// deletes the entries older than [`LOG_DAYS`]: the log never grows past a month.
pub fn log(conn: &Connection, id: i64, action: Action, source: &str) -> rusqlite::Result<()> {
    let at = now();
    let name: Option<String> =
        conn.query_row("SELECT name FROM spesa WHERE id=?", [id], |r| r.get(0)).optional()?;
    let Some(name) = name else { return Ok(()) };
    conn.execute(
        "INSERT INTO log (at, product, action, source) VALUES (?, ?, ?, ?)",
        params![at, name, action.label(), source],
    )?;
    conn.execute("DELETE FROM log WHERE at < ?", [at - LOG_DAYS * DAY])?;
    #[cfg(not(test))]
    eprintln!("lista: {name}: {} ({source})", action.label());
    Ok(())
}

/// The log of the list, newest first, with a human-readable local time.
pub fn load_log(conn: &Connection) -> rusqlite::Result<Vec<LogEntry>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT id, {}, product, action, source FROM log ORDER BY id DESC",
        when_sql("at")
    ))?;
    stmt.query_map([], |r| {
        Ok(LogEntry { id: r.get(0)?, when: r.get(1)?, product: r.get(2)?, action: r.get(3)?, source: r.get(4)? })
    })?
    .collect()
}

/// SQL turning the Unix time in `column` into "oggi 10:32", "ieri 18:05" or
/// "18/11 09:15" (local time); '' if it is NULL.
fn when_sql(column: &str) -> String {
    format!(
        "CASE
           WHEN {column} IS NULL THEN ''
           WHEN date({column}, 'unixepoch', 'localtime') = date('now', 'localtime')
             THEN 'oggi ' || strftime('%H:%M', {column}, 'unixepoch', 'localtime')
           WHEN date({column}, 'unixepoch', 'localtime') = date('now', 'localtime', '-1 day')
             THEN 'ieri ' || strftime('%H:%M', {column}, 'unixepoch', 'localtime')
           ELSE strftime('%d/%m %H:%M', {column}, 'unixepoch', 'localtime')
         END"
    )
}

/// Fills `history.taken_at` on insert (see CreateTables.sql).
const TAKEN_AT_TRIGGER: &str = "
CREATE TRIGGER IF NOT EXISTS history_taken_at AFTER INSERT ON history
WHEN NEW.taken_at IS NULL
BEGIN
	UPDATE history SET taken_at = CAST(strftime('%s', 'now') AS INTEGER) WHERE id = NEW.id;
END;
";

/// How many recently taken products are shown.
const RECENTLY_REMOVED: i64 = 20;

/// Days of history kept: enough to learn monthly (and rarer) habits.
const HISTORY_DAYS: i64 = 400;

static DB_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Path of `database.db` inside `dir`.
pub fn db_path(dir: &Path) -> PathBuf {
    dir.join("database.db")
}

/// How long to wait for a database locked by another connection before giving
/// up with "database is locked". Long on purpose: on the Raspberry Pi's SD card a
/// commit normally takes a few ms, but while the kernel writes back a few MB (e.g.
/// 30 s after a deploy) each `fsync` can take seconds, and a commit makes several:
/// 5 s (Python's default) was measured not to be enough. Waiting is harmless: on
/// the phone the change is already shown.
const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// Opens the database, waiting up to [`BUSY_TIMEOUT`] when it is locked.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    Ok(conn)
}

/// Selects `<dir>/database.db` as the server database, creating missing tables.
pub fn init(dir: &Path) -> anyhow::Result<()> {
    let path = db_path(dir);
    let conn = open(&path)?;
    use_wal(&conn)?;
    ensure_schema(&conn)?;
    DB_PATH
        .set(path)
        .map_err(|_| anyhow::anyhow!("database already initialized"))
}

/// Creates missing tables and upgrades databases created by the Python app
/// (adds `history.taken_at` and its trigger). Never deletes data.
/// Switches the database to WAL (write-ahead log), once: the setting is stored in
/// the file, so it holds for every program using it (Python app, `sqlite3`).
///
/// With the default rollback journal a commit makes several `fsync`s and, while it
/// writes, nobody can read: on the Pi's SD card that sometimes lasted seconds and
/// the app said "database is locked". With WAL readers and the writer do not block
/// each other and a commit makes one `fsync` (`synchronous` stays FULL: a confirmed
/// change survives a power cut). WAL adds `database.db-wal` and `-shm` next to the
/// database: a copy must be made with `sqlite3 .backup` (as tools/backup-db.sh
/// does), not by copying `database.db` alone.
pub fn use_wal(conn: &Connection) -> rusqlite::Result<()> {
    let mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        // e.g. a file system that cannot share memory: rollback journal, as before
        eprintln!("database: WAL not available, journal mode {mode}");
    }
    Ok(())
}

pub fn ensure_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(ENSURE_TABLES)?;
    let has_taken_at = conn
        .prepare("SELECT 1 FROM pragma_table_info('history') WHERE name = 'taken_at'")?
        .exists([])?;
    if !has_taken_at {
        conn.execute_batch("ALTER TABLE history ADD COLUMN taken_at INTEGER")?;
    }
    conn.execute_batch(TAKEN_AT_TRIGGER)?;
    crate::areas::ensure_schema(conn)
}

/// Runs database work on a fresh connection (blocking, for background threads).
pub fn with_db<T>(f: impl FnOnce(&mut Connection) -> rusqlite::Result<T>) -> anyhow::Result<T> {
    let path = DB_PATH.get().ok_or_else(|| anyhow::anyhow!("database not initialized"))?;
    Ok(f(&mut open(path)?)?)
}

/// Runs blocking database work on a fresh connection, off the async runtime.
pub async fn run<T, F>(f: F) -> Result<T, leptos::prelude::ServerFnError>
where
    T: Send + 'static,
    F: FnOnce(&mut Connection) -> rusqlite::Result<T> + Send + 'static,
{
    use leptos::prelude::ServerFnError;
    let path = DB_PATH
        .get()
        .ok_or_else(|| ServerFnError::new("database not initialized"))?
        .clone();
    tokio::task::spawn_blocking(move || f(&mut open(&path)?))
        .await
        .map_err(ServerFnError::new)?
        .map_err(ServerFnError::new)
}

// ---------------------------------------------------------------------------
// Change detection

/// Watches the database for committed changes, made by anyone: this server,
/// another program (e.g. the Python app), the `sqlite3` shell, or the file being
/// replaced. The returned counter is incremented at every change.
///
/// The operating system tells when a file in the database's directory is written,
/// created, removed or renamed (inotify on Linux, FSEvents on macOS): the
/// database itself, its `-journal`/`-wal` files, a restored copy. Each notice is
/// confirmed with `PRAGMA data_version` on a dedicated connection, which changes
/// only when another connection commits: one commit makes several notices, some
/// in the middle of the write. A check every [`FALLBACK_CHECK`] covers notices
/// that never come (network disk, inotify limit reached); without notifications
/// at all the database is checked every `poll_interval`.
pub fn watch_changes(poll_interval: Duration) -> tokio::sync::watch::Receiver<u64> {
    let path = DB_PATH.get().expect("db::init must be called first").clone();
    let (tx, rx) = tokio::sync::watch::channel(0u64);
    let (fs_tx, fs_rx) = std::sync::mpsc::channel();
    let fs_watcher = watch_directory(&path, fs_tx);
    let wait = match &fs_watcher {
        Ok(_) => FALLBACK_CHECK,
        Err(e) => {
            eprintln!("db-watcher: no filesystem notifications ({e}): checking every {poll_interval:?}");
            poll_interval
        }
    };
    let db_name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    std::thread::Builder::new()
        .name("db-watcher".into())
        .spawn(move || {
            let _fs_watcher = fs_watcher; // notifications stop when it is dropped
            let mut watcher = Watcher::default();
            if let Err(e) = watcher.poll(&path) {
                watcher.fail(&e);
            }
            while !tx.is_closed() {
                match fs_rx.recv_timeout(wait) {
                    Ok(event) => {
                        if !concerns(&event, &db_name) {
                            continue;
                        }
                        // the rest of the write: one check for the whole commit
                        std::thread::sleep(SETTLE);
                        while fs_rx.try_recv().is_ok() {}
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    // no notifications at all: plain polling
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(wait),
                }
                match watcher.poll(&path) {
                    Ok(true) => tx.send_modify(|n| *n += 1),
                    Ok(false) => {}
                    Err(e) => watcher.fail(&e),
                }
            }
        })
        .expect("cannot start the db-watcher thread");
    rx
}

/// Check of the database when no notification arrives.
const FALLBACK_CHECK: Duration = Duration::from_secs(60);
/// Pause after the first notification, to let the commit finish.
const SETTLE: Duration = Duration::from_millis(20);

/// Notifications for the directory of the database. Only writes, creations,
/// removals and renames: reads (ours included) would wake the watcher for nothing.
fn watch_directory(
    db: &Path,
    tx: std::sync::mpsc::Sender<notify::Result<notify::Event>>,
) -> notify::Result<notify::RecommendedWatcher> {
    use notify::{EventKindMask, Watcher as _};
    let kinds = EventKindMask::CREATE
        | EventKindMask::REMOVE
        | EventKindMask::MODIFY_DATA
        | EventKindMask::MODIFY_NAME;
    let mut watcher = notify::RecommendedWatcher::new(tx, notify::Config::default().with_event_kinds(kinds))?;
    let dir = match db.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    };
    watcher.watch(dir, notify::RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

/// Whether a notification is about the database (`database.db`, `database.db-journal`,
/// `-wal`, `-shm`) and not another file of the directory, e.g. `last_number.txt`.
/// Errors count as "maybe": the check is cheap.
fn concerns(event: &notify::Result<notify::Event>, db_name: &str) -> bool {
    match event {
        Ok(event) => event.paths.iter().any(|p| {
            p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(db_name))
        }),
        Err(_) => true,
    }
}

#[derive(Default)]
struct Watcher {
    /// Open connection, last `data_version` and identity of the watched file.
    current: Option<(Connection, i64, u64)>,
    /// Whether a first successful poll happened (the initial open is not a change).
    started: bool,
    /// Last error, logged only once.
    last_error: Option<String>,
}

impl Watcher {
    /// Returns `true` if the database changed since the previous call.
    fn poll(&mut self, path: &Path) -> anyhow::Result<bool> {
        let id = file_id(path)?;
        if let Some((conn, version, watched_id)) = &mut self.current
            && *watched_id == id
        {
            let v: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
            return Ok(std::mem::replace(version, v) != v);
        }
        // First poll, file replaced, or recovering from an error: (re)open.
        let conn = open(path)?;
        let v: i64 = conn.query_row("PRAGMA data_version", [], |r| r.get(0))?;
        self.current = Some((conn, v, id));
        self.last_error = None;
        Ok(std::mem::replace(&mut self.started, true))
    }

    fn fail(&mut self, e: &anyhow::Error) {
        self.current = None;
        let msg = format!("{e:#}");
        if self.last_error.as_ref() != Some(&msg) {
            eprintln!("db-watcher: {msg}");
            self.last_error = Some(msg);
        }
    }
}

/// Identity of the file, to notice when it is replaced (inode on Unix).
fn file_id(path: &Path) -> std::io::Result<u64> {
    let meta = std::fs::metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(meta.ino())
    }
    #[cfg(not(unix))]
    {
        Ok(meta.len())
    }
}

// ---------------------------------------------------------------------------
// Queries

/// Integer value of a column that may contain text (SQLite is dynamically typed).
fn int_of(v: &SqlValue) -> i64 {
    match v {
        SqlValue::Integer(i) => *i,
        SqlValue::Real(f) => f.trunc() as i64,
        SqlValue::Text(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

fn product_from_row(r: &Row) -> rusqlite::Result<Product> {
    let name = match r.get::<_, SqlValue>(1)? {
        SqlValue::Text(s) => s,
        other => int_of(&other).to_string(),
    };
    Ok(Product {
        id: r.get(0)?,
        name,
        count: int_of(&r.get(2)?),
        area: r.get(3)?,
    })
}

fn products(conn: &Connection, sql: &str) -> rusqlite::Result<Vec<Product>> {
    let mut stmt = conn.prepare(sql)?;
    stmt.query_map([], product_from_row)?.collect()
}

/// Products taken most recently (and not back on the list), newest first,
/// with a human-readable local time ("oggi 10:32", "ieri 18:05", "18/11 09:15").
fn recently_removed(conn: &Connection) -> rusqlite::Result<Vec<Removed>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT s.id, s.name, s.count, p.area_id, {}
         FROM (SELECT spesa_id, MAX(id) AS last FROM history GROUP BY spesa_id) AS latest
         JOIN history AS h ON h.id = latest.last
         JOIN spesa AS s ON s.id = latest.spesa_id
         LEFT JOIN product_areas AS p ON p.spesa_id = s.id
         WHERE s.toTake = 0
         ORDER BY h.id DESC
         LIMIT ?",
        when_sql("h.taken_at")
    ))?;
    stmt.query_map([RECENTLY_REMOVED], |r| {
        Ok(Removed { product: product_from_row(r)?, when: r.get(4)? })
    })?
    .collect()
}

/// Current time, Unix seconds.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Catalog products due to be bought again at time `now`, most overdue first
/// (products dismissed with "non ora" are left out until their time).
fn suggested(conn: &Connection, catalog: &[Product], now: i64) -> rusqlite::Result<Vec<Suggested>> {
    let mut purchases: BTreeMap<i64, Vec<i64>> = BTreeMap::new();
    let mut stmt = conn.prepare(
        "SELECT spesa_id, taken_at FROM history WHERE taken_at IS NOT NULL ORDER BY taken_at",
    )?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))? {
        let (id, at) = row?;
        purchases.entry(id).or_default().push(at);
    }
    let postponed: HashSet<i64> = conn
        .prepare("SELECT spesa_id FROM postponed WHERE until > ?")?
        .query_map([now], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;

    let mut due: Vec<(f64, Suggested)> = catalog
        .iter()
        .filter(|p| !postponed.contains(&p.id))
        .filter_map(|p| {
            let times = purchases.get(&p.id)?;
            let interval = usual_interval(times)?;
            let last = *times.last()?;
            is_due(last, interval, now).then(|| {
                let overdue = (now - last) as f64 / interval as f64;
                let every_days = ((interval + DAY / 2) / DAY).max(1);
                (overdue, Suggested { product: p.clone(), every_days, days_ago: (now - last) / DAY })
            })
        })
        .collect();
    due.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(due.into_iter().map(|(_, s)| s).collect())
}

/// Catalog, shopping list, recently taken and suggested products.
pub fn load_state(conn: &Connection) -> rusqlite::Result<State> {
    load_state_at(conn, now())
}

fn load_state_at(conn: &Connection, now: i64) -> rusqlite::Result<State> {
    let catalog = products(
        conn,
        "SELECT id, name, count,
                    (SELECT area_id FROM product_areas p WHERE p.spesa_id = spesa.id)
             FROM spesa WHERE toTake=0 ORDER BY count DESC, name",
    )?;
    Ok(State {
        removed: recently_removed(conn)?,
        suggested: suggested(conn, &catalog, now)?,
        catalog,
        list: products(
            conn,
            "SELECT id, name, count,
                    (SELECT area_id FROM product_areas p WHERE p.spesa_id = spesa.id)
             FROM spesa
             WHERE toTake=1 AND id NOT IN (SELECT spesa_id FROM on_hold) ORDER BY name",
        )?,
        held: products(
            conn,
            "SELECT id, name, count,
                    (SELECT area_id FROM product_areas p WHERE p.spesa_id = spesa.id)
             FROM spesa
             WHERE toTake=1 AND id IN (SELECT spesa_id FROM on_hold) ORDER BY name",
        )?,
        sessions: closed_sessions(conn)?,
        areas: crate::areas::names(conn)?,
        shops: crate::areas::shops(conn)?,
        problems: Vec::new(), // filled by api::get_state
    })
}

/// "Non ora": hides a suggestion for `days` days.
pub fn postpone(conn: &Connection, id: i64, days: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO postponed (spesa_id, until) VALUES (?, ?)",
        params![id, now() + days.max(1) * DAY],
    )?;
    Ok(())
}

/// Number of products of the current shopping: on the list and not on hold.
pub fn count_on_list(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row(
        "SELECT COUNT(*) FROM spesa WHERE toTake=1 AND id NOT IN (SELECT spesa_id FROM on_hold)",
        [],
        |r| r.get(0),
    )
}

/// Puts a product on the list by name, creating it if it does not exist. Without
/// an `area` an existing product keeps its own, a new one goes to "Varie".
pub fn add_product(conn: &Connection, name: &str, area: Option<i64>) -> rusqlite::Result<()> {
    let name = normalize_name(name);
    if name.is_empty() {
        return Ok(());
    }
    let existing: Option<i64> = conn
        .query_row("SELECT id FROM spesa WHERE name=?", [&name], |r| r.get(0))
        .optional()?;
    let listed = match existing {
        Some(id) => {
            let was_listed = on_list(conn, id)?;
            // asked for again while on hold: it is wanted in this shopping
            conn.execute("DELETE FROM on_hold WHERE spesa_id=?", [id])?;
            conn.execute(
                "UPDATE spesa SET toTake=1, count=count+1 WHERE id=?",
                [id],
            )?;
            if let Some(area) = area {
                crate::areas::set_product_area(conn, id, area)?;
            }
            (!was_listed).then_some(id)
        }
        None => {
            conn.execute(
                "INSERT INTO spesa (name, quantity, category, count, toTake) VALUES (?, 0, 0, 0, 1)",
                [&name],
            )?;
            let id = conn.last_insert_rowid();
            if let Some(area) = area {
                crate::areas::set_product_area(conn, id, area)?;
            }
            Some(id)
        }
    };
    if let Some(id) = listed {
        log(conn, id, Action::Listed, FROM_APP)?;
    }
    Ok(())
}

/// Is product `id` on the list (to take)?
fn on_list(conn: &Connection, id: i64) -> rusqlite::Result<bool> {
    Ok(conn
        .query_row("SELECT toTake FROM spesa WHERE id=?", [id], |r| r.get::<_, bool>(0))
        .optional()?
        .unwrap_or(false))
}

/// Puts a product on the list from a voice assistant, which gives only a name
/// (often lowercase): an existing product is matched ignoring case and keeps
/// its name and area; a new one goes to "Varie" (the area of number 0).
pub fn add_from_voice(conn: &mut Connection, name: &str) -> rusqlite::Result<()> {
    let name = capitalize(&normalize_name(name));
    if name.is_empty() {
        return Ok(());
    }
    let existing: Option<i64> = conn
        .query_row("SELECT id FROM spesa WHERE name = ? COLLATE NOCASE", [&name], |r| r.get(0))
        .optional()?;
    let listed = match existing {
        // counts as a purchase only if it was not already on the list; asked for
        // again while on hold: it is wanted in this shopping
        Some(id) => {
            let was_listed = on_list(conn, id)?;
            conn.execute("DELETE FROM on_hold WHERE spesa_id=?", [id])?;
            conn.execute(
                "UPDATE spesa SET count = count + (toTake = 0), toTake = 1 WHERE id = ?",
                [id],
            )?;
            (!was_listed).then_some(id)
        }
        None => {
            conn.execute(
                "INSERT INTO spesa (name, quantity, category, count, toTake) VALUES (?, 0, 0, 0, 1)",
                [&name],
            )?;
            Some(conn.last_insert_rowid())
        }
    };
    if let Some(id) = listed {
        log(conn, id, Action::Listed, FROM_ALEXA)?;
    }
    Ok(())
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Puts a catalog product back on the list, possibly renaming it.
/// An empty name deletes the product.
pub fn put_back(conn: &Connection, id: i64, name: &str) -> rusqlite::Result<()> {
    let name = normalize_name(name);
    if name.is_empty() {
        log(conn, id, Action::Deleted, FROM_APP)?;
        conn.execute("DELETE FROM spesa WHERE id=?", [id])?;
    } else {
        let was_listed = on_list(conn, id)?;
        conn.execute(
            "UPDATE spesa SET toTake=1, name=?, count=count+1 WHERE id=?",
            params![name, id],
        )?;
        if !was_listed {
            log(conn, id, Action::Listed, FROM_APP)?;
        }
    }
    Ok(())
}

/// Undoes "taken": the product goes back on the list and its last history
/// entry is removed. Does nothing if the product is already on the list.
pub fn restore(conn: &mut Connection, id: i64) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    if tx.execute("UPDATE spesa SET toTake=1 WHERE id=? AND toTake=0", [id])? > 0 {
        tx.execute(
            "DELETE FROM history WHERE id = (SELECT MAX(id) FROM history WHERE spesa_id=?)",
            [id],
        )?;
        log(&tx, id, Action::Relisted, FROM_UNDO)?;
    }
    tx.commit()
}

/// Undoes "put back on the list": the product leaves the list without counting
/// as a purchase. Does nothing if it is no longer on the list.
pub fn unlist(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    if conn.execute(
        "UPDATE spesa SET toTake=0, count=MAX(count-1, 0) WHERE id=? AND toTake=1",
        [id],
    )? > 0
    {
        log(conn, id, Action::Unlisted, FROM_UNDO)?;
    }
    Ok(())
}

/// "Tutti in lista": puts the given catalog products on the list, each counted
/// as asked for once more. Returns those actually put on it (the others were
/// on the list already, or deleted), so that undoing touches only them.
pub fn put_back_all(conn: &mut Connection, ids: &[i64]) -> rusqlite::Result<Vec<i64>> {
    let tx = conn.transaction()?;
    let mut added = Vec::new();
    for &id in ids {
        if tx.execute("UPDATE spesa SET toTake=1, count=count+1 WHERE id=? AND toTake=0", [id])? > 0 {
            log(&tx, id, Action::Listed, FROM_ALL)?;
            added.push(id);
        }
    }
    tx.commit()?;
    Ok(added)
}

/// Undoes [`put_back_all`]: the products leave the list without counting as a
/// purchase. Those no longer on the list are left alone.
pub fn unlist_all(conn: &mut Connection, ids: &[i64]) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    for &id in ids {
        if tx.execute("UPDATE spesa SET toTake=0, count=MAX(count-1, 0) WHERE id=? AND toTake=1", [id])? > 0 {
            log(&tx, id, Action::Unlisted, FROM_UNDO)?;
        }
    }
    tx.commit()
}

/// Undoes "non ora".
pub fn unpostpone(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM postponed WHERE spesa_id=?", [id])?;
    Ok(())
}

/// Renames a product, wherever it is (list or catalog). Returns the name of
/// another product that already has that name (ignoring case), in which case
/// nothing changes. An empty name changes nothing.
pub fn rename(conn: &Connection, id: i64, name: &str) -> rusqlite::Result<Option<String>> {
    let name = normalize_name(name);
    if name.is_empty() {
        return Ok(None);
    }
    let taken: Option<String> = conn
        .query_row(
            "SELECT name FROM spesa WHERE name = ? COLLATE NOCASE AND id != ?",
            params![name, id],
            |r| r.get(0),
        )
        .optional()?;
    if taken.is_none() {
        conn.execute("UPDATE spesa SET name=? WHERE id=?", params![name, id])?;
    }
    Ok(taken)
}

/// Marks a product as bought, recording it in the history (kept for
/// `HISTORY_DAYS` days) and clearing a "non ora" on it.
///
/// If it was the last product of the shopping (on the list and not on hold), the
/// shopping is over: it is recorded in `shopping_sessions` ("Spesa finita..." is
/// sent for it, see `notify`) and the products on hold come back on the list,
/// for the next shopping.
pub fn take(conn: &mut Connection, id: i64) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    if on_list(&tx, id)? {
        log(&tx, id, Action::Taken, FROM_APP)?;
    }
    let was_active = tx.execute(
        "UPDATE spesa SET toTake=0 WHERE id=? AND toTake=1 AND id NOT IN (SELECT spesa_id FROM on_hold)",
        [id],
    )? > 0;
    tx.execute("UPDATE spesa SET toTake=0 WHERE id=?", [id])?; // also if on hold (not from the UI)
    tx.execute("INSERT INTO history (spesa_id) VALUES (?)", [id])?;
    tx.execute("DELETE FROM postponed WHERE spesa_id=?", [id])?;
    tx.execute("DELETE FROM on_hold WHERE spesa_id=?", [id])?;
    tx.execute(
        "DELETE FROM history WHERE taken_at < CAST(strftime('%s', 'now') AS INTEGER) - ?",
        [HISTORY_DAYS * DAY],
    )?;
    if was_active && count_on_list(&tx)? == 0 {
        close_shopping(&tx)?;
    }
    tx.commit()
}

/// The shopping is over: it is recorded in `shopping_sessions` ("Spesa finita..."
/// is sent for it, see `notify`) and the products on hold come back on the list.
fn close_shopping(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute("INSERT INTO shopping_sessions (closed_at) VALUES (?)", [now()])?;
    conn.execute("DELETE FROM on_hold", [])?;
    Ok(())
}

/// "Accantona": the product stays on the list but out of the current shopping;
/// it comes back when the shopping is over (see [`take`]). Only for products
/// on the list.
///
/// If it was the last product of the shopping and something was taken since the
/// last shopping closed, the shopping is over, as when the last product is taken
/// (the rest is left for the next one). Only putting products on hold, without
/// taking anything, closes nothing.
pub fn hold(conn: &mut Connection, id: i64) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    let held = tx.execute(
        "INSERT OR IGNORE INTO on_hold (spesa_id, since) SELECT id, ? FROM spesa WHERE id=? AND toTake=1",
        params![now(), id],
    )? > 0;
    if held && count_on_list(&tx)? == 0 {
        let taken: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM history WHERE taken_at > \
             COALESCE((SELECT MAX(closed_at) FROM shopping_sessions), 0))",
            [],
            |r| r.get(0),
        )?;
        if taken {
            close_shopping(&tx)?;
        }
    }
    tx.commit()
}

/// Puts a product on hold back into the current shopping.
pub fn unhold(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM on_hold WHERE spesa_id=?", [id])?;
    Ok(())
}

/// How many shoppings have been closed (it only grows): "Spesa finita..." is
/// sent when it changes, and the app celebrates.
pub fn closed_sessions(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("SELECT COALESCE(MAX(id), 0) FROM shopping_sessions", [], |r| r.get(0))
}

// ---------------------------------------------------------------------------
// Text helpers

/// NFKC normalization, typographic apostrophes turned into `'`, surrounding spaces removed.
pub fn normalize_name(s: &str) -> String {
    s.nfkc()
        .collect::<String>()
        .replace(['\u{2019}', '\u{2018}'], "'")
        .trim()
        .to_string()
}

/// Parses one line of `lista.txt` (`[x] <quantity> <category> <name...>`).
///
/// Returns `(quantity, category, name)`, or `None` if the line is malformed.
pub fn parse_lista_line(line: &str) -> Option<(i64, i64, String)> {
    let cleaned = line.replace("[x]", "").replace("[]", "").replace("[ ]", "");
    let mut parts = cleaned.split_whitespace();
    let quantity = parts.next()?.parse().ok()?;
    let category = parts.next()?.parse().ok()?;
    let name = parts.collect::<Vec<_>>().join(" ");
    (!name.is_empty()).then_some((quantity, category, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(CREATE_TABLES).unwrap();
        crate::areas::ensure_schema(&conn).unwrap();
        conn
    }

    #[test]
    fn parses_lista_lines() {
        assert_eq!(
            parse_lista_line("[ ] 1 66 Mozzarella 2 conf \n"),
            Some((1, 66, "Mozzarella 2 conf".into()))
        );
        assert_eq!(parse_lista_line("[x] 750 71 Tritata"), Some((750, 71, "Tritata".into())));
        assert_eq!(parse_lista_line("[x] 1 66"), None);
        assert_eq!(parse_lista_line("[x] a 66 Pane"), None);
        assert_eq!(parse_lista_line(""), None);
    }

    #[test]
    fn renames_unless_the_name_is_taken() {
        let conn = memory_db();
        add_product(&conn, "Latte", None).unwrap();
        add_product(&conn, "Pane", None).unwrap();
        let id = |name: &str| -> i64 {
            conn.query_row("SELECT id FROM spesa WHERE name=?", [name], |r| r.get(0)).unwrap()
        };
        let (latte, pane) = (id("Latte"), id("Pane"));
        assert_eq!(rename(&conn, latte, " Latte intero ").unwrap(), None);
        assert_eq!(id("Latte intero"), latte);
        assert_eq!(rename(&conn, pane, "latte INTERO").unwrap(), Some("Latte intero".into()));
        assert_eq!(id("Pane"), pane);
        assert_eq!(rename(&conn, pane, "pane").unwrap(), None); // own name, other case
        assert_eq!(id("pane"), pane);
        assert_eq!(rename(&conn, pane, "  ").unwrap(), None);
        assert_eq!(id("pane"), pane);
    }

    #[test]
    fn undo_put_back_and_postpone() {
        let mut conn = memory_db();
        add_product(&conn, "Latte", None).unwrap();
        let id: i64 = conn.query_row("SELECT id FROM spesa", [], |r| r.get(0)).unwrap();
        take(&mut conn, id).unwrap();
        let row = |conn: &Connection| -> (i64, i64, i64) {
            conn.query_row("SELECT toTake, count, category FROM spesa WHERE id=?", [id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap()
        };
        let before = row(&conn);
        put_back(&conn, id, "Latte").unwrap();
        assert_eq!(row(&conn).0, 1);
        unlist(&conn, id).unwrap();
        assert_eq!(row(&conn), before);
        unlist(&conn, id).unwrap(); // not on the list: nothing changes
        assert_eq!(row(&conn), before);

        postpone(&conn, id, 5).unwrap();
        unpostpone(&conn, id).unwrap();
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM postponed", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn all_on_the_list_and_undo() {
        let mut conn = memory_db();
        for name in ["Latte", "Pane", "Uova"] {
            add_product(&conn, name, None).unwrap();
        }
        let id = |conn: &Connection, name: &str| -> i64 {
            conn.query_row("SELECT id FROM spesa WHERE name=?", [name], |r| r.get(0)).unwrap()
        };
        let (latte, pane, uova) = (id(&conn, "Latte"), id(&conn, "Pane"), id(&conn, "Uova"));
        take(&mut conn, latte).unwrap();
        take(&mut conn, pane).unwrap();
        // "Uova" is still on the list: not added, and left alone by the undo
        let rows = |conn: &Connection| -> Vec<(i64, i64)> {
            let mut s = conn.prepare("SELECT toTake, count FROM spesa ORDER BY id").unwrap();
            s.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(Result::unwrap).collect()
        };
        let before = rows(&conn);
        let added = put_back_all(&mut conn, &[latte, pane, uova, 999]).unwrap();
        assert_eq!(added, vec![latte, pane]);
        assert_eq!(rows(&conn), vec![(1, 1), (1, 1), (1, 0)]);
        unlist_all(&mut conn, &added).unwrap();
        assert_eq!(rows(&conn), before);
    }

    #[test]
    fn database_in_wal_mode() {
        let dir = std::env::temp_dir().join(format!("spesa-wal-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = db_path(&dir);
        let conn = open(&path).unwrap();
        use_wal(&conn).unwrap();
        ensure_schema(&conn).unwrap();
        add_product(&conn, "Pane", None).unwrap();
        // the setting is in the file: a new connection finds it, and sees the data
        let other = open(&path).unwrap();
        let mode: String = other.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
        assert_eq!(mode, "wal");
        assert_eq!(count_on_list(&other).unwrap(), 1);
        drop((conn, other));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn on_hold_until_the_shopping_is_over() {
        let mut conn = memory_db();
        for name in ["Latte", "Pane", "Uova"] {
            add_product(&conn, name, None).unwrap();
        }
        let id = |name: &str| -> i64 {
            conn.query_row("SELECT id FROM spesa WHERE name=?", [name], |r| r.get(0)).unwrap()
        };
        let (latte, pane, uova) = (id("Latte"), id("Pane"), id("Uova"));
        hold(&mut conn, uova).unwrap();
        hold(&mut conn, 999).unwrap(); // not a product: nothing
        let state = load_state(&conn).unwrap();
        assert_eq!(state.list.len(), 2);
        assert_eq!(state.held.iter().map(|p| p.id).collect::<Vec<_>>(), vec![uova]);
        assert_eq!(count_on_list(&conn).unwrap(), 2);

        take(&mut conn, latte).unwrap();
        assert_eq!(closed_sessions(&conn).unwrap(), 0); // Pane still to take
        take(&mut conn, pane).unwrap();
        // shopping over: one closed, Uova back on the list for the next one
        let state = load_state(&conn).unwrap();
        assert_eq!(state.sessions, 1);
        assert!(state.held.is_empty());
        assert_eq!(state.list.iter().map(|p| p.id).collect::<Vec<_>>(), vec![uova]);

        // on hold and asked for again (app or Alexa): wanted now
        hold(&mut conn, uova).unwrap();
        add_from_voice(&mut conn, "uova").unwrap();
        assert_eq!(count_on_list(&conn).unwrap(), 1);
        // back from hold by hand, then the shopping closes again
        hold(&mut conn, uova).unwrap();
        unhold(&conn, uova).unwrap();
        take(&mut conn, uova).unwrap();
        assert_eq!(closed_sessions(&conn).unwrap(), 2);
    }

    #[test]
    fn holding_the_last_product_closes_the_shopping() {
        let mut conn = memory_db();
        for name in ["Pane", "Uova", "Latte"] {
            add_product(&conn, name, None).unwrap();
        }
        let id = |c: &Connection, name: &str| -> i64 {
            c.query_row("SELECT id FROM spesa WHERE name=?", [name], |r| r.get(0)).unwrap()
        };
        let (pane, uova, latte) = (id(&conn, "Pane"), id(&conn, "Uova"), id(&conn, "Latte"));

        // only put on hold, nothing taken: no shopping to close
        hold(&mut conn, latte).unwrap();
        unhold(&conn, latte).unwrap();
        hold(&mut conn, pane).unwrap();
        hold(&mut conn, uova).unwrap();
        hold(&mut conn, latte).unwrap();
        assert_eq!(closed_sessions(&conn).unwrap(), 0);
        for p in [pane, uova, latte] {
            unhold(&conn, p).unwrap();
        }

        // Pane taken, Uova on hold, then the last one (Latte) on hold too: over
        take(&mut conn, pane).unwrap();
        hold(&mut conn, uova).unwrap();
        assert_eq!(closed_sessions(&conn).unwrap(), 0); // Latte still to take
        hold(&mut conn, latte).unwrap();
        let state = load_state(&conn).unwrap();
        assert_eq!(state.sessions, 1);
        assert!(state.held.is_empty());
        assert_eq!(state.list.len(), 2, "Uova and Latte back on the list for the next shopping");

        // next shopping: putting them on hold again, without taking anything, closes nothing
        // (Pane was taken in the shopping already closed, in the same second it closed)
        hold(&mut conn, uova).unwrap();
        hold(&mut conn, latte).unwrap();
        assert_eq!(closed_sessions(&conn).unwrap(), 1);
    }

    #[test]
    fn log_of_the_list() {
        let mut conn = memory_db();
        let entries = |c: &Connection| -> Vec<(String, String, String)> {
            let mut log = load_log(c).unwrap();
            log.reverse(); // oldest first
            log.into_iter().map(|e| (e.product, e.action, e.source)).collect()
        };
        let id = |c: &Connection, name: &str| -> i64 {
            c.query_row("SELECT id FROM spesa WHERE name=?", [name], |r| r.get(0)).unwrap()
        };
        add_product(&conn, "Banane", None).unwrap();
        add_product(&conn, "Banane", None).unwrap(); // already on the list: nothing new
        add_from_voice(&mut conn, "pomodorini").unwrap();
        add_from_voice(&mut conn, "POMODORINI").unwrap(); // already on the list
        let (banane, pomodorini) = (id(&conn, "Banane"), id(&conn, "Pomodorini"));
        take(&mut conn, banane).unwrap();
        restore(&mut conn, banane).unwrap();
        take(&mut conn, banane).unwrap();
        take(&mut conn, pomodorini).unwrap();
        let added = put_back_all(&mut conn, &[banane, pomodorini]).unwrap();
        unlist_all(&mut conn, &added).unwrap();
        put_back(&conn, banane, "Banane").unwrap();
        unlist(&conn, banane).unwrap();
        put_back(&conn, pomodorini, "").unwrap(); // deleted
        let e = |p: &str, a: Action, s: &str| (p.to_string(), a.label().to_string(), s.to_string());
        assert_eq!(
            entries(&conn),
            vec![
                e("Banane", Action::Listed, FROM_APP),
                e("Pomodorini", Action::Listed, FROM_ALEXA),
                e("Banane", Action::Taken, FROM_APP),
                e("Banane", Action::Relisted, FROM_UNDO),
                e("Banane", Action::Taken, FROM_APP),
                e("Pomodorini", Action::Taken, FROM_APP),
                e("Banane", Action::Listed, FROM_ALL),
                e("Pomodorini", Action::Listed, FROM_ALL),
                e("Banane", Action::Unlisted, FROM_UNDO),
                e("Pomodorini", Action::Unlisted, FROM_UNDO),
                e("Banane", Action::Listed, FROM_APP),
                e("Banane", Action::Unlisted, FROM_UNDO),
                e("Pomodorini", Action::Deleted, FROM_APP),
            ]
        );
        assert!(load_log(&conn).unwrap()[0].when.starts_with("oggi "));

        // a month later the old entries are gone at the next change
        conn.execute("UPDATE log SET at = at - ? * ? - 1", [LOG_DAYS, DAY]).unwrap();
        add_product(&conn, "Latte", None).unwrap();
        assert_eq!(entries(&conn), vec![e("Latte", Action::Listed, FROM_APP)]);
    }

    #[test]
    fn normalizes_names() {
        assert_eq!(normalize_name(" l\u{2019}olio "), "l'olio");
        assert_eq!(normalize_name("\u{FB01}letto"), "filetto");
    }

    #[test]
    fn shopping_flow() {
        let mut conn = memory_db();
        add_product(&conn, "Pane", None).unwrap();
        add_product(&conn, "Latte", None).unwrap();
        add_product(&conn, "  ", None).unwrap(); // ignored
        let state = load_state(&conn).unwrap();
        assert_eq!(state.list.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Latte", "Pane"]);
        assert!(state.catalog.is_empty());

        let pane = state.list[1].id;
        take(&mut conn, pane).unwrap();
        assert_eq!(count_on_list(&conn).unwrap(), 1);

        // adding an existing product by name increments its counter
        add_product(&conn, "Pane", None).unwrap();
        let state = load_state(&conn).unwrap();
        assert_eq!(state.list[1], Product { id: pane, name: "Pane".into(), count: 1, area: Some(1) });

        take(&mut conn, pane).unwrap();
        put_back(&conn, pane, "Pane integrale").unwrap();
        let state = load_state(&conn).unwrap();
        assert_eq!(state.list[1].name, "Pane integrale");
        assert_eq!(state.list[1].count, 2);

        // empty name deletes
        put_back(&conn, pane, "").unwrap();
        assert_eq!(load_state(&conn).unwrap().list.len(), 1);
    }

    #[test]
    fn watcher_sees_other_connections_and_replaced_files() {
        let dir = std::env::temp_dir().join(format!("spesa-watch-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("database.db");
        let _ = std::fs::remove_file(&path);
        open(&path).unwrap().execute_batch(CREATE_TABLES).unwrap();

        let mut w = Watcher::default();
        assert!(!w.poll(&path).unwrap(), "initial open is not a change");
        assert!(!w.poll(&path).unwrap());

        add_product(&open(&path).unwrap(), "Pane", None).unwrap();
        assert!(w.poll(&path).unwrap(), "commit by another connection");
        assert!(!w.poll(&path).unwrap());

        // file replaced (e.g. copied over with scp)
        let tmp = dir.join("new.db");
        open(&tmp).unwrap().execute_batch(CREATE_TABLES).unwrap();
        std::fs::rename(&tmp, &path).unwrap();
        assert!(w.poll(&path).unwrap(), "file replaced");

        // file missing, then back
        std::fs::rename(&path, &tmp).unwrap();
        w.poll(&path).unwrap_err();
        w.fail(&anyhow::anyhow!("missing"));
        std::fs::rename(&tmp, &path).unwrap();
        assert!(w.poll(&path).unwrap(), "file back after an error");

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn recently_removed_and_restore() {
        let mut conn = memory_db();
        for name in ["Pane", "Latte", "Uova"] {
            add_product(&conn, name, None).unwrap();
        }
        take(&mut conn, 1).unwrap();
        take(&mut conn, 3).unwrap();
        let removed = load_state(&conn).unwrap().removed;
        let names: Vec<_> = removed.iter().map(|r| r.product.name.as_str()).collect();
        assert_eq!(names, ["Uova", "Pane"], "newest first");
        assert!(removed[0].when.starts_with("oggi "), "{}", removed[0].when);

        restore(&mut conn, 3).unwrap();
        let state = load_state(&conn).unwrap();
        assert_eq!(state.removed.len(), 1);
        assert!(state.list.iter().any(|p| p.name == "Uova"));
        let history: i64 = conn.query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0)).unwrap();
        assert_eq!(history, 1, "restore removes the history entry");
        restore(&mut conn, 3).unwrap(); // already on the list: no-op
        assert_eq!(load_state(&conn).unwrap().list.len(), 2);
    }

    #[test]
    fn adds_from_voice() {
        let mut conn = memory_db();
        add_product(&conn, "Latte soia", Some(10)).unwrap();
        take(&mut conn, 1).unwrap();

        add_from_voice(&mut conn, "latte soia").unwrap(); // existing, any case
        add_from_voice(&mut conn, "  uova ").unwrap(); // new
        add_from_voice(&mut conn, "UOVA").unwrap(); // already on the list
        add_from_voice(&mut conn, " ").unwrap(); // ignored

        let state = load_state(&conn).unwrap();
        let list: Vec<_> = state.list.iter().map(|p| (p.name.as_str(), p.area, p.count)).collect();
        assert_eq!(list, [("Latte soia", Some(10), 1), ("Uova", Some(1), 0)]);
    }

    #[test]
    fn upgrades_python_schema() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE history (id INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT UNIQUE, spesa_id INTEGER NOT NULL);
             INSERT INTO history (spesa_id) VALUES (7);",
        )
        .unwrap();
        ensure_schema(&conn).unwrap();
        ensure_schema(&conn).unwrap(); // idempotent
        // what the Python app does: insert without a time
        conn.execute("INSERT INTO history (spesa_id) VALUES (8)", []).unwrap();
        let times: Vec<Option<i64>> = conn
            .prepare("SELECT taken_at FROM history ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(times[0], None, "old rows have no time");
        assert!(times[1].unwrap() > 1_700_000_000, "trigger sets the time");
    }

    #[test]
    fn history_keeps_the_last_400_days() {
        let mut conn = memory_db();
        add_product(&conn, "Pane", None).unwrap();
        let t = now();
        for days_ago in [500, 401, 399, 10] {
            conn.execute(
                "INSERT INTO history (spesa_id, taken_at) VALUES (1, ?)",
                [t - days_ago * DAY],
            )
            .unwrap();
        }
        take(&mut conn, 1).unwrap();
        let kept: i64 = conn.query_row("SELECT COUNT(*) FROM history", [], |r| r.get(0)).unwrap();
        assert_eq!(kept, 3, "399 and 10 days ago, plus today");
    }

    #[test]
    fn suggests_by_frequency() {
        let mut conn = memory_db();
        for name in ["Latte", "Detersivo", "Pane", "Nuovo"] {
            add_product(&conn, name, None).unwrap();
        }
        conn.execute("UPDATE spesa SET toTake=0", []).unwrap();
        let now = 1_000 * DAY;
        let buy = |id: i64, days_ago: i64| {
            conn.execute("INSERT INTO history (spesa_id, taken_at) VALUES (?, ?)", [id, now - days_ago * DAY]).unwrap();
        };
        // Latte weekly, last 8 days ago -> due (overdue 8/7)
        for d in [36, 29, 22, 15, 8] { buy(1, d) }
        // Detersivo monthly, last 28 days ago -> due (28/30 >= 0.9)
        for d in [88, 58, 28] { buy(2, d) }
        // Pane weekly, last 3 days ago -> not due
        for d in [17, 10, 3] { buy(3, d) }
        // Nuovo bought once -> unknown frequency
        buy(4, 40);

        let s = load_state_at(&conn, now).unwrap().suggested;
        let got: Vec<_> = s.iter().map(|s| (s.product.name.as_str(), s.every_days, s.days_ago)).collect();
        assert_eq!(got, [("Latte", 7, 8), ("Detersivo", 30, 28)]);

        // products on the list are not suggested
        conn.execute("UPDATE spesa SET toTake=1 WHERE id=1", []).unwrap();
        assert_eq!(load_state_at(&conn, now).unwrap().suggested.len(), 1);
        conn.execute("UPDATE spesa SET toTake=0 WHERE id=1", []).unwrap();

        // "non ora" hides it until the time given
        conn.execute("INSERT INTO postponed (spesa_id, until) VALUES (1, ?)", [now + 7 * DAY]).unwrap();
        assert_eq!(load_state_at(&conn, now).unwrap().suggested.len(), 1);
        let later: Vec<_> = load_state_at(&conn, now + 8 * DAY).unwrap().suggested
            .into_iter().map(|s| s.product.name).collect();
        assert_eq!(later, ["Latte", "Pane", "Detersivo"], "after the postponement (Pane is due by then)");
        // taking the product clears the postponement
        take(&mut conn, 1).unwrap();
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM postponed", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }
}
