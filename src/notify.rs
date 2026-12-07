//! Background checks of the server (server only), at every change of the database
//! and anyway every [`INTERVAL`]:
//!
//! - **shopping done**: when a shopping is closed (its last product taken, see
//!   `db::take`, or the last one put on hold, see `db::hold`; products on hold do
//!   not count), "Spesa finita..." is sent to
//!   Telegram. The last closed shopping already notified is kept in
//!   `<data>/last_session.txt`, so a restart does not send the message again.
//!   The message is deleted from the chat a day later ([`SHOPPING_DONE_LIFETIME`]);
//!   the ones still to delete are in `<data>/telegram_to_delete.txt`.
//!   With [`Config::alexa_announce`], Alexa also says it on the chosen Echo
//!   devices: `ALEXA_TEXT` in `config.ini`, read at every announcement (no
//!   restart needed), or "La spesa è finita".
//! - **problems** ([`Problem`]): something that stopped working and needs a hand,
//!   shown at the top of the app ([`problems`]) and sent once to Telegram, with
//!   another message when it is fixed:
//!   - database backup: `tools/backup-db.sh` writes the result of every run to a
//!     status file; a failed backup, or no backup for too long, is a problem;
//!   - Alexa: the synchronization reports its problems with [`set_problem`]
//!     (see `alexa::spawn`);
//!   - restore drill: `restore-db.sh --test --status` (weekly, from cron) writes
//!     a status file like the backup's, next to it; a failed drill, or none for
//!     too long, is a problem. No file: the drill is not set up, nothing to say;
//!   - automatic update: `install-release.sh` leaves `.release-fallita` next to
//!     the program when a version failed and was rolled back. Shown in the app
//!     only: the script itself has already told Telegram.
//!
//! Telegram is configured in `<data>/config.ini`, as for the Python app:
//!
//! ```ini
//! [DEFAULT]
//! TELEGRAM_TOKEN = 123456:ABC...
//! TELEGRAM_CHAT_ID = -100123456
//! ```

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::Context;

use crate::db::{closed_sessions, with_db};
use crate::model::DAY;

/// Longest pause between two checks (without changes to the database).
pub const INTERVAL: Duration = Duration::from_secs(10 * 60);

const SHOPPING_DONE: &str = "Spesa finita...";

// ---------------------------------------------------------------------------
// Problems

/// What a problem is about; each one has at most one current problem.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Problem {
    Backup,
    RestoreTest,
    Update,
    Alexa,
}

impl Problem {
    fn label(self) -> &'static str {
        match self {
            Problem::Backup => "Backup dei database",
            Problem::RestoreTest => "Prova di ripristino dei backup",
            Problem::Update => "Aggiornamento automatico",
            Problem::Alexa => "Lista di Alexa",
        }
    }

    /// Whether it is sent to Telegram too (not when someone else already did).
    fn to_telegram(self) -> bool {
        self != Problem::Update
    }
}

/// A restore drill older than this is a problem: it runs every week.
const RESTORE_TEST_MAX_AGE: Duration = Duration::from_secs(8 * 24 * 3600);
/// Left by `install-release.sh` next to the program when a version failed.
const UPDATE_FAILED_FILE: &str = ".release-fallita";

/// Current problems.
static PROBLEMS: Mutex<BTreeMap<Problem, String>> = Mutex::new(BTreeMap::new());
/// Wakes the checks up when a problem changes, to tell Telegram at once.
static PROBLEMS_CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Sets (`Some`) or clears (`None`) the problem of `what`.
pub fn set_problem(what: Problem, problem: Option<String>) {
    let Ok(mut problems) = PROBLEMS.lock() else { return };
    let changed = match problem {
        Some(p) => problems.insert(what, p.clone()).as_ref() != Some(&p),
        None => problems.remove(&what).is_some(),
    };
    if changed {
        PROBLEMS_CHANGED.notify_one();
    }
}

/// Current problems, as shown at the top of the app ("Backup dei database: …").
pub fn problems() -> Vec<String> {
    current_problems().iter().map(|(what, p)| format!("{}: {p}", what.label())).collect()
}

fn current_problems() -> BTreeMap<Problem, String> {
    PROBLEMS.lock().map(|p| p.clone()).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Telegram

/// Telegram chat the messages are sent to.
#[derive(Clone, Debug)]
pub struct Telegram {
    token: String,
    chat_id: String,
}

impl Telegram {
    /// Reads `TELEGRAM_TOKEN` and `TELEGRAM_CHAT_ID` from the `[DEFAULT]` section of `config.ini`.
    pub fn load(config_ini: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(config_ini)
            .with_context(|| format!("reading {}", config_ini.display()))?;
        let mut config = read_default_section(&text);
        let mut take = |key: &str| {
            config
                .remove(key)
                .filter(|v| !v.is_empty())
                .with_context(|| format!("{key} missing in {}", config_ini.display()))
        };
        Ok(Self { token: take("TELEGRAM_TOKEN")?, chat_id: take("TELEGRAM_CHAT_ID")? })
    }

    fn url(&self, method: &str) -> String {
        // SPESA_TELEGRAM_API: another address, to try it without sending real messages
        let api = std::env::var("SPESA_TELEGRAM_API").unwrap_or_else(|_| "https://api.telegram.org".into());
        format!("{api}/bot{}/{method}", self.token)
    }

    /// Sends a message (blocking); returns its id, if Telegram gave it.
    pub fn send(&self, text: &str) -> anyhow::Result<Option<i64>> {
        let mut response = ureq::get(&self.url("sendMessage"))
            .query("chat_id", &self.chat_id)
            .query("text", text)
            .call()
            .context("sending the Telegram message")?;
        let body = response.body_mut().read_to_string().unwrap_or_default();
        Ok(message_id(&body))
    }

    /// Deletes message `id` of the chat (blocking). Telegram refuses
    /// ([`Deleted::Refused`]) a message already deleted by hand, or older than 48 hours.
    fn delete(&self, id: i64) -> anyhow::Result<Deleted> {
        let result = ureq::get(&self.url("deleteMessage"))
            .query("chat_id", &self.chat_id)
            .query("message_id", id.to_string())
            .call();
        match result {
            Ok(_) => Ok(Deleted::Yes),
            Err(ureq::Error::StatusCode(400)) => Ok(Deleted::Refused),
            Err(e) => Err(e).context("deleting the Telegram message"),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Deleted {
    Yes,
    /// Telegram will never delete it: no point in trying again.
    Refused,
}

/// `result.message_id` of a `sendMessage` answer.
fn message_id(body: &str) -> Option<i64> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    value.get("result")?.get("message_id")?.as_i64()
}

// ---------------------------------------------------------------------------
// "Spesa finita..." deleted the day after

/// "Spesa finita..." is deleted from the chat this long after it was sent
/// (Telegram lets a bot delete its messages for 48 hours).
const SHOPPING_DONE_LIFETIME: i64 = DAY;
/// Messages still to delete, one per line: `<when> <message id>` (unix time),
/// so a restart does not forget them.
const TO_DELETE_FILE: &str = "telegram_to_delete.txt";

fn read_to_delete(file: &Path) -> Vec<(i64, i64)> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let (when, id) = line.trim().split_once(' ')?;
            Some((when.trim().parse().ok()?, id.trim().parse().ok()?))
        })
        .collect()
}

fn write_to_delete(file: &Path, messages: &[(i64, i64)]) -> anyhow::Result<()> {
    let text: String = messages.iter().map(|(when, id)| format!("{when} {id}\n")).collect();
    std::fs::write(file, text).with_context(|| format!("writing {}", file.display()))
}

/// Remembers to delete message `id` at time `when`.
fn schedule_delete(data_dir: &Path, when: i64, id: i64) -> anyhow::Result<()> {
    let file = data_dir.join(TO_DELETE_FILE);
    let mut messages = read_to_delete(&file);
    messages.push((when, id));
    write_to_delete(&file, &messages)
}

/// Deletes the messages whose time has come; the others (and those that failed
/// for a network error) stay for the next check.
fn delete_old_messages(data_dir: &Path, telegram: &Telegram, now: i64) -> anyhow::Result<()> {
    let file = data_dir.join(TO_DELETE_FILE);
    let messages = read_to_delete(&file);
    if messages.is_empty() {
        return Ok(());
    }
    let mut keep = Vec::new();
    let mut error = None;
    for (when, id) in messages {
        if when > now || error.is_some() {
            keep.push((when, id));
            continue;
        }
        match telegram.delete(id) {
            Ok(Deleted::Yes) => eprintln!("notify: \"{SHOPPING_DONE}\" deleted from Telegram"),
            Ok(Deleted::Refused) => eprintln!("notify: Telegram did not delete message {id}: already deleted?"),
            Err(e) => {
                keep.push((when, id));
                error = Some(e);
            }
        }
    }
    write_to_delete(&file, &keep)?;
    error.map_or(Ok(()), Err)
}

/// Minimal INI reader: the keys (upper-cased) of the `[DEFAULT]` section.
fn read_default_section(text: &str) -> HashMap<String, String> {
    let mut in_default = false;
    let mut out = HashMap::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            in_default = section.trim() == "DEFAULT";
        } else if in_default && let Some(pos) = line.find(['=', ':']) {
            let (k, v) = line.split_at(pos);
            out.insert(k.trim().to_uppercase(), v[1..].trim().to_string());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Backup status

/// What `tools/backup-db.sh` writes at the end of every run.
#[derive(Debug, PartialEq)]
struct BackupStatus {
    /// Unix time of the run.
    time: i64,
    ok: bool,
    /// Errors of the run (empty if `ok`).
    message: String,
}

/// Parses the status file: `key=value` lines `time`, `ok` (1/0) and `message`.
fn parse_status(text: &str) -> Option<BackupStatus> {
    let mut values: HashMap<&str, &str> = HashMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            values.insert(k.trim(), v.trim());
        }
    }
    Some(BackupStatus {
        time: values.get("time")?.parse().ok()?,
        ok: *values.get("ok")? == "1",
        message: values.get("message").copied().unwrap_or_default().to_string(),
    })
}

/// The problem to show, given the status file content (`None` if missing) at time `now`.
fn backup_problem_at(status: Option<&str>, now: i64, max_age: Duration) -> Option<String> {
    let Some(status) = status else {
        return Some("nessun backup trovato: il backup notturno non è mai partito?".into());
    };
    let Some(status) = parse_status(status) else {
        return Some("file di stato del backup illeggibile".into());
    };
    let when = describe_when(status.time);
    if !status.ok {
        let message = if status.message.is_empty() { "errore sconosciuto" } else { &status.message };
        return Some(format!("backup fallito {when}: {message}"));
    }
    if now - status.time > max_age.as_secs() as i64 {
        return Some(format!("ultimo backup riuscito {when}: il backup notturno non parte più?"));
    }
    None
}

/// "il 27/11 alle 03:30" (local time of the server). Always absolute: the text is
/// also used to tell whether the problem changed, so it must not change by itself.
fn describe_when(time: i64) -> String {
    let (day, hm) = local_day_and_time(time);
    format!("il {day} alle {hm}")
}

/// ("dd/mm", "hh:mm") in the server's time zone, via `date` (no time-zone crate needed).
fn local_day_and_time(time: i64) -> (String, String) {
    let out = std::process::Command::new("date")
        .args(["-d", &format!("@{time}"), "+%d/%m %H:%M"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok());
    match out.as_deref().map(str::trim).and_then(|s| s.split_once(' ')) {
        Some((day, hm)) => (day.to_string(), hm.to_string()),
        // `date -d @…` is GNU (the Pi); elsewhere fall back to UTC
        None => {
            let (days, secs) = (time.div_euclid(DAY), time.rem_euclid(DAY));
            let (_, m, d) = civil_from_days(days);
            (format!("{d:02}/{m:02}"), format!("{:02}:{:02} UTC", secs / 3600, secs % 3600 / 60))
        }
    }
}

/// Days since 1970-01-01 → (year, month, day). Algorithm by Howard Hinnant.
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The problem of the restore drill, given its status file (`None`: not set up).
fn restore_test_problem_at(status: Option<&str>, now: i64) -> Option<String> {
    let status = status?;
    let Some(status) = parse_status(status) else {
        return Some("file di stato della prova illeggibile".into());
    };
    let when = describe_when(status.time);
    if !status.ok {
        let message = if status.message.is_empty() { "errore sconosciuto" } else { &status.message };
        return Some(format!("prova fallita {when}: {message}"));
    }
    if now - status.time > RESTORE_TEST_MAX_AGE.as_secs() as i64 {
        return Some(format!("ultima prova riuscita {when}: la prova settimanale non parte più?"));
    }
    None
}

/// The problem of the automatic update, given the content of `.release-fallita`.
fn update_problem(failed: Option<&str>) -> Option<String> {
    let version = failed?.trim();
    let version = if version.is_empty() { "nuova" } else { version };
    Some(format!(
        "la versione {version} non si è installata ed è stata annullata (vedi auto-update.log sul server)"
    ))
}

// ---------------------------------------------------------------------------
// The checks

/// What to check; `None` fields are skipped.
pub struct Config {
    /// Directory of `database.db` and `last_session.txt`.
    pub data_dir: PathBuf,
    pub telegram: Option<Telegram>,
    /// Alexa login file and devices (see `alexa::select_devices`) that announce
    /// the end of the shopping.
    pub alexa_announce: Option<(PathBuf, String)>,
    /// Status file written by `tools/backup-db.sh`.
    pub backup_status: Option<PathBuf>,
    /// A backup older than this is a problem.
    pub backup_max_age: Duration,
    /// Status file of the restore drill (`restore-db.sh --test --status`).
    pub restore_test_status: Option<PathBuf>,
    /// Directory of the program, where `install-release.sh` leaves
    /// `.release-fallita`.
    pub program_dir: Option<PathBuf>,
}

impl Config {
    /// The status file of the restore drill: `db-restore-test.status` next to
    /// the backup's.
    pub fn restore_test_status_for(backup_status: &Path) -> PathBuf {
        backup_status.with_file_name("db-restore-test.status")
    }
}

/// Starts the checks: at every change of the database (`changes`, from
/// [`crate::db::watch_changes`], so "Spesa finita..." leaves as soon as the list
/// is empty), when a problem changes, and anyway every [`INTERVAL`] (backup status
/// file, retry of a failed Telegram message). Must be called inside the Tokio runtime.
pub fn spawn(config: Config, mut changes: tokio::sync::watch::Receiver<u64>) {
    tokio::spawn(async move {
        let mut checker = Checker { config, notified: BTreeMap::new(), last_error: None };
        let mut watching = true;
        loop {
            // database, files and Telegram are blocking: off the async runtime
            checker = match tokio::task::spawn_blocking(move || {
                checker.run();
                checker
            })
            .await
            {
                Ok(checker) => checker,
                Err(e) => {
                    eprintln!("notify: stopped ({e})");
                    return;
                }
            };
            tokio::select! {
                changed = changes.changed(), if watching => watching = changed.is_ok(),
                () = PROBLEMS_CHANGED.notified() => {}
                () = tokio::time::sleep(INTERVAL) => {}
            }
        }
    });
}

struct Checker {
    config: Config,
    /// Problems already sent to Telegram.
    notified: BTreeMap<Problem, String>,
    /// Last error, logged only once.
    last_error: Option<String>,
}

impl Checker {
    fn run(&mut self) {
        let config = &self.config;
        let mut errors = Vec::new();
        if (config.telegram.is_some() || config.alexa_announce.is_some())
            && let Err(e) = check_shopping_done(&config.data_dir, config.telegram.as_ref(), config.alexa_announce.as_ref())
        {
            errors.push(format!("shopping done: {e:#}"));
        }
        if let Some(telegram) = &config.telegram
            && let Err(e) = delete_old_messages(&config.data_dir, telegram, crate::db::now())
        {
            errors.push(format!("deleting \"{SHOPPING_DONE}\": {e:#}"));
        }
        if let Some(file) = &config.backup_status {
            let status = std::fs::read_to_string(file).ok();
            let problem = backup_problem_at(status.as_deref(), crate::db::now(), config.backup_max_age);
            set_problem(Problem::Backup, problem);
        }
        if let Some(file) = &config.restore_test_status {
            let status = std::fs::read_to_string(file).ok();
            set_problem(Problem::RestoreTest, restore_test_problem_at(status.as_deref(), crate::db::now()));
        }
        if let Some(dir) = &config.program_dir {
            let failed = std::fs::read_to_string(dir.join(UPDATE_FAILED_FILE)).ok();
            set_problem(Problem::Update, update_problem(failed.as_deref()));
        }

        // tell Telegram what changed since the last message
        let current = current_problems();
        let whats: std::collections::BTreeSet<Problem> =
            current.keys().chain(self.notified.keys()).copied().collect();
        for what in whats {
            let (before, now) = (self.notified.get(&what), current.get(&what));
            if before == now {
                continue;
            }
            match notify_problem(config.telegram.as_ref(), what, before.is_some(), now) {
                Ok(()) => match now {
                    Some(p) => {
                        self.notified.insert(what, p.clone());
                    }
                    None => {
                        self.notified.remove(&what);
                    }
                },
                Err(e) => errors.push(format!("{} notice: {e:#}", what.label())),
            }
        }
        // log each error once, not at every check
        let error = (!errors.is_empty()).then(|| errors.join("; "));
        if error != self.last_error {
            match &error {
                Some(e) => eprintln!("notify: {e}"),
                None => eprintln!("notify: working again"),
            }
            self.last_error = error;
        }
    }
}

/// What Alexa says when the shopping is over, if `config.ini` has no `ALEXA_TEXT`.
const SHOPPING_DONE_ALEXA: &str = "La spesa è finita";

/// What Alexa says: `ALEXA_TEXT` in `<data>/config.ini` (read now, so it can be
/// changed while the server runs), or [`SHOPPING_DONE_ALEXA`].
fn alexa_text(data_dir: &Path) -> String {
    std::fs::read_to_string(data_dir.join("config.ini"))
        .ok()
        .and_then(|ini| read_default_section(&ini).remove("ALEXA_TEXT"))
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| SHOPPING_DONE_ALEXA.to_string())
}

/// Sends "Spesa finita..." when a shopping was closed since the last message, and
/// has Alexa announce it.
fn check_shopping_done(
    data_dir: &Path,
    telegram: Option<&Telegram>,
    alexa: Option<&(PathBuf, String)>,
) -> anyhow::Result<()> {
    let file = data_dir.join("last_session.txt");
    let closed = with_db(|conn| closed_sessions(conn))?;
    let notified = std::fs::read_to_string(&file).ok().and_then(|s| s.trim().parse::<i64>().ok());
    match shopping_done(closed, notified) {
        Done::Nothing => return Ok(()),
        Done::Send => {
            if let Some(telegram) = telegram {
                let id = telegram.send(SHOPPING_DONE)?; // on error nothing is saved: retried next time
                eprintln!("notify: shopping closed, \"{SHOPPING_DONE}\" sent to Telegram");
                // deleted the day after (a failure here must not send it again)
                if let Some(id) = id
                    && let Err(e) = schedule_delete(data_dir, crate::db::now() + SHOPPING_DONE_LIFETIME, id)
                {
                    eprintln!("notify: {e:#}");
                }
            }
            // Alexa: once, best effort (a failure is logged, Telegram is not retried for it)
            if let Some((login, names)) = alexa {
                let text = alexa_text(data_dir);
                match announce(login, names, &text) {
                    Ok(devices) => eprintln!("notify: \"{text}\" announced on {devices}"),
                    Err(e) => eprintln!("notify: Alexa announcement failed: {e:#}"),
                }
            }
        }
        Done::Remember => {}
    }
    std::fs::write(&file, closed.to_string()).with_context(|| format!("writing {}", file.display()))
}

/// Announces `text` on the chosen Echo devices; returns their names.
fn announce(login: &Path, names: &str, text: &str) -> anyhow::Result<String> {
    let mut alexa = crate::alexa::Alexa::load(login)?;
    let devices = crate::alexa::select_devices(&mut alexa, names).map_err(|e| anyhow::anyhow!("{e}"))?;
    alexa.announce(text, &devices).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(devices.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(", "))
}

#[derive(Debug, PartialEq)]
enum Done {
    Nothing,
    /// Send "Spesa finita..." and remember `closed`.
    Send,
    /// Only remember `closed`: the first time (shoppings closed before are not
    /// news), or the database was replaced by an older one.
    Remember,
}

/// What to do, with `closed` shoppings closed and the last one notified.
fn shopping_done(closed: i64, notified: Option<i64>) -> Done {
    match notified {
        None => Done::Remember,
        Some(n) if closed > n => Done::Send,
        Some(n) if closed < n => Done::Remember,
        Some(_) => Done::Nothing,
    }
}

/// Tells Telegram about a new problem, or that the previous one is fixed.
fn notify_problem(
    telegram: Option<&Telegram>,
    what: Problem,
    had_problem: bool,
    now: Option<&String>,
) -> anyhow::Result<()> {
    let text = match (had_problem, now) {
        (_, Some(problem)) => format!("⚠️ SpesaApp – {}: {problem}", what.label()),
        (true, None) => format!("✅ SpesaApp – {}: funziona di nuovo", what.label()),
        (false, None) => return Ok(()),
    };
    eprintln!("notify: {text}");
    if !what.to_telegram() {
        return Ok(());
    }
    match telegram {
        Some(telegram) => telegram.send(&text).map(drop),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3600;
    const MAX_AGE: Duration = Duration::from_secs(30 * 3600);

    #[test]
    fn reads_the_default_section_only() {
        let ini = "[DEFAULT]\nTELEGRAM_TOKEN = 1:abc\ntelegram_chat_id: -100\n# x = y\n[other]\nTELEGRAM_TOKEN = no\n";
        let c = read_default_section(ini);
        assert_eq!(c.get("TELEGRAM_TOKEN").map(String::as_str), Some("1:abc"));
        assert_eq!(c.get("TELEGRAM_CHAT_ID").map(String::as_str), Some("-100"));
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn parses_the_status_file() {
        let s = parse_status("time=1700000000\nok=0\nmessage=copia su gdrive: fallita\n").unwrap();
        assert_eq!(s, BackupStatus { time: 1_700_000_000, ok: false, message: "copia su gdrive: fallita".into() });
        assert_eq!(parse_status("ok=1\n"), None);
    }

    #[test]
    fn backup_problems() {
        let now = 1_764_400_000;
        let ok = |t: i64| format!("time={t}\nok=1\nmessage=\n");
        assert_eq!(backup_problem_at(Some(&ok(now - HOUR)), now, MAX_AGE), None);
        assert!(backup_problem_at(Some(&ok(now - 31 * HOUR)), now, MAX_AGE).unwrap().contains("non parte più"));
        let failed = format!("time={now}\nok=0\nmessage=copia fallita\n");
        assert!(backup_problem_at(Some(&failed), now, MAX_AGE).unwrap().ends_with("copia fallita"));
        assert!(backup_problem_at(None, now, MAX_AGE).unwrap().contains("nessun backup"));
        assert!(backup_problem_at(Some("rotto"), now, MAX_AGE).unwrap().contains("illeggibile"));
    }

    #[test]
    fn restore_test_problems() {
        let now = 1_764_400_000;
        let ok = |t: i64| format!("time={t}\nok=1\nmessage=\n");
        assert_eq!(restore_test_problem_at(None, now), None); // not set up
        assert_eq!(restore_test_problem_at(Some(&ok(now - 7 * 24 * HOUR)), now), None);
        assert!(restore_test_problem_at(Some(&ok(now - 9 * 24 * HOUR)), now).unwrap().contains("non parte più"));
        let failed = format!("time={now}\nok=0\nmessage=Spesa: download fallito\n");
        assert!(restore_test_problem_at(Some(&failed), now).unwrap().ends_with("Spesa: download fallito"));
        assert!(restore_test_problem_at(Some("rotto"), now).unwrap().contains("illeggibile"));
    }

    #[test]
    fn update_problems() {
        assert_eq!(update_problem(None), None);
        assert!(update_problem(Some("0.5.18\n")).unwrap().starts_with("la versione 0.5.18 non"));
        assert!(update_problem(Some("")).unwrap().starts_with("la versione nuova non"));
        assert!(!Problem::Update.to_telegram() && Problem::Backup.to_telegram());
    }

    #[test]
    fn problems_are_set_and_cleared() {
        set_problem(Problem::Alexa, Some("login non valido".into()));
        assert!(problems().contains(&"Lista di Alexa: login non valido".to_string()));
        set_problem(Problem::Alexa, None);
        assert!(!problems().iter().any(|p| p.starts_with("Lista di Alexa")));
    }

    #[test]
    fn backup_problem_is_noticed_and_then_cleared() {
        let dir = std::env::temp_dir().join(format!("spesa-notify-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let status = dir.join("db-backup.status");
        let config = Config {
            data_dir: dir.clone(),
            telegram: None,
            alexa_announce: None,
            backup_status: Some(status.clone()),
            backup_max_age: MAX_AGE,
            restore_test_status: Some(Config::restore_test_status_for(&status)),
            program_dir: Some(dir.clone()),
        };
        let mut checker = Checker { config, notified: BTreeMap::new(), last_error: None };
        let now = crate::db::now();

        std::fs::write(&status, format!("time={now}\nok=0\nmessage=copia fallita\n")).unwrap();
        checker.run();
        assert!(checker.notified.get(&Problem::Backup).unwrap().ends_with("copia fallita"));
        assert!(problems().iter().any(|p| p.starts_with("Backup dei database: backup fallito")));

        std::fs::write(&status, format!("time={now}\nok=1\nmessage=\n")).unwrap();
        checker.run();
        assert!(!checker.notified.contains_key(&Problem::Backup));
        assert!(!problems().iter().any(|p| p.starts_with("Backup dei database")));

        // a failed update: in the app, not to Telegram (install-release.sh did it)
        std::fs::write(dir.join(UPDATE_FAILED_FILE), "0.5.99\n").unwrap();
        checker.run();
        assert!(problems().iter().any(|p| p.starts_with("Aggiornamento automatico: la versione 0.5.99")));
        assert!(checker.notified.contains_key(&Problem::Update)); // "sent" = skipped, not retried
        std::fs::remove_file(dir.join(UPDATE_FAILED_FILE)).unwrap();
        // the restore drill: next to the backup status
        std::fs::write(dir.join("db-restore-test.status"), format!("time={now}\nok=0\nmessage=x\n")).unwrap();
        checker.run();
        assert!(!problems().iter().any(|p| p.starts_with("Aggiornamento automatico")));
        assert!(problems().iter().any(|p| p.starts_with("Prova di ripristino dei backup: prova fallita")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn shopping_done_once_per_closed_shopping() {
        assert_eq!(shopping_done(3, None), Done::Remember); // first run: no message
        assert_eq!(shopping_done(3, Some(3)), Done::Nothing);
        assert_eq!(shopping_done(4, Some(3)), Done::Send);
        assert_eq!(shopping_done(1, Some(3)), Done::Remember); // older database
    }

    #[test]
    fn alexa_text_from_config_ini() {
        let dir = std::env::temp_dir().join(format!("spesa-alexa-text-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(alexa_text(&dir), "La spesa è finita"); // no config.ini
        std::fs::write(dir.join("config.ini"), "[DEFAULT]\nTELEGRAM_TOKEN = x\n").unwrap();
        assert_eq!(alexa_text(&dir), "La spesa è finita"); // no ALEXA_TEXT
        std::fs::write(dir.join("config.ini"), "[DEFAULT]\nALEXA_TEXT = Spesa fatta, grazie!\n").unwrap();
        assert_eq!(alexa_text(&dir), "Spesa fatta, grazie!");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn message_id_of_the_answer() {
        assert_eq!(message_id(r#"{"ok":true,"result":{"message_id":42,"text":"x"}}"#), Some(42));
        assert_eq!(message_id(r#"{"ok":true}"#), None);
        assert_eq!(message_id("rotto"), None);
    }

    #[test]
    fn messages_to_delete_are_kept_until_their_time() {
        let dir = std::env::temp_dir().join(format!("spesa-to-delete-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(TO_DELETE_FILE);
        assert!(read_to_delete(&file).is_empty()); // no file
        schedule_delete(&dir, 1000, 7).unwrap();
        schedule_delete(&dir, 2000, 8).unwrap();
        std::fs::write(&file, std::fs::read_to_string(&file).unwrap() + "rotta\n").unwrap();
        assert_eq!(read_to_delete(&file), vec![(1000, 7), (2000, 8)]);
        // not their time yet: Telegram is not called, nothing changes
        let telegram = Telegram { token: "x".into(), chat_id: "1".into() };
        delete_old_messages(&dir, &telegram, 999).unwrap();
        assert_eq!(read_to_delete(&file), vec![(1000, 7), (2000, 8)]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_421), (2025, 11, 29));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
    }
}
