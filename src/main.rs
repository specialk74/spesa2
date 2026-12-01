//! SpesaApp web server.
//!
//! Usage: `spesa --port 9080 --path <data-dir> [--site <dir>] [--alexa <login.json>]`

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderValue, header};
use axum::response::Response;
use axum::response::Redirect;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::routing::get;
use tokio::sync::watch;
use tokio_stream::{Stream, StreamExt, wrappers::WatchStream};
use clap::Parser;
use leptos::prelude::*;
use leptos_axum::{LeptosRoutes, generate_route_list};
use tower_http::services::ServeDir;
use spesa::app::{App, shell};

#[derive(Parser, Debug)]
#[command(about = "SpesaApp - shopping list web server")]
struct Args {
    /// TCP port to listen on, on all interfaces (default: from Cargo.toml, 9080)
    #[arg(long)]
    port: Option<u16>,
    /// Directory containing database.db
    #[arg(long, default_value = ".")]
    path: PathBuf,
    /// Login file written by tools/alexa_login.py: enables the import of the
    /// Alexa shopping list (items are moved to SpesaApp and deleted from Alexa)
    #[arg(long)]
    alexa: Option<PathBuf>,
    /// Only show the items of the Alexa shopping list (read-only) and exit
    #[arg(long, requires = "alexa")]
    alexa_check: bool,
    /// Only list the Alexa devices of the account (to choose --alexa-announce) and exit
    #[arg(long, requires = "alexa")]
    alexa_devices: bool,
    /// When a shopping is closed, also announce "La spesa è finita" on these Echo
    /// devices: names as listed by --alexa-devices, separated by commas, or "*" for
    /// all the Echo devices
    #[arg(long, requires = "alexa")]
    alexa_announce: Option<String>,
    /// Announce this text on the --alexa-announce devices now, and exit (a test)
    #[arg(long, requires = "alexa_announce")]
    alexa_say: Option<String>,
    /// Seconds between two checks of the Alexa shopping list
    #[arg(long, default_value_t = 30)]
    alexa_interval: u64,
    /// Send "Spesa finita..." to Telegram when the list becomes empty; also sends
    /// the backup problems. Reads TELEGRAM_TOKEN and TELEGRAM_CHAT_ID from
    /// `<path>/config.ini`.
    #[arg(long)]
    telegram: bool,
    /// Status file written by tools/backup-db.sh: a failed or missing backup is
    /// shown at the top of the app (and sent to Telegram with --telegram). The
    /// restore drill (tools/restore-db.sh --test --status) writes
    /// db-restore-test.status next to it, checked the same way
    #[arg(long)]
    backup_status: Option<PathBuf>,
    /// Hours after which the last backup is too old (the nightly backup stopped)
    #[arg(long, default_value_t = 30)]
    backup_max_age: u64,
    /// Directory with the web assets built by cargo-leptos (pkg/).
    /// Default: `site` next to the executable if present, otherwise target/site.
    #[arg(long)]
    site: Option<PathBuf>,
}

/// How often the database is checked for changes when the operating system cannot
/// notify them (normally it does: see `db::watch_changes`).
const WATCH_INTERVAL: Duration = Duration::from_millis(500);

/// Server-Sent Events stream: one `db` event every time the database changes.
fn db_events(changes: watch::Receiver<u64>) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = WatchStream::from_changes(changes)
        .map(|n| Ok(Event::default().event("db").data(n.to_string())));
    Sse::new(stream).keep_alive(KeepAlive::default())
}

/// Makes the browser check every time that its copy (above all `pkg/spesa.js`
/// and `pkg/spesa.wasm`) is still current. Without it, after an update the browser
/// may keep running the old WASM on the new pages: hydration fails and the links
/// stop working. Unchanged files cost only a short "304 Not Modified" reply.
async fn no_cache(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response
}

/// `site` directory next to the executable, used when deployed.
fn site_next_to_exe() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.join("site");
    dir.join("pkg").is_dir().then_some(dir)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();

    if args.alexa_devices {
        let login = args.alexa.as_deref().expect("required by clap");
        let devices = spesa::alexa::Alexa::load(login)?.devices().map_err(|e| anyhow::anyhow!("{e}"))?;
        println!("Dispositivi Alexa ({}):", devices.len());
        for d in devices {
            println!(
                "  {:<30} {:<8} {}{}",
                d.name,
                d.family,
                if d.online { "online" } else { "offline" },
                if d.speaks() { "" } else { "  (non fa annunci)" }
            );
        }
        return Ok(());
    }
    if let Some(text) = &args.alexa_say {
        let login = args.alexa.as_deref().expect("required by clap");
        let names = args.alexa_announce.as_deref().expect("required by clap");
        let mut alexa = spesa::alexa::Alexa::load(login)?;
        let devices = spesa::alexa::select_devices(&mut alexa, names).map_err(|e| anyhow::anyhow!("{e}"))?;
        alexa.announce(text, &devices).map_err(|e| anyhow::anyhow!("{e}"))?;
        let names: Vec<_> = devices.iter().map(|d| d.name.as_str()).collect();
        println!("Annunciato su: {}", names.join(", "));
        return Ok(());
    }
    if args.alexa_check {
        let login = args.alexa.as_deref().expect("required by clap");
        let items = spesa::alexa::Alexa::load(login)?
            .peek()
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        println!("Lista della spesa di Alexa: {} elementi", items.len());
        for item in items {
            println!("  - {}", item.name);
        }
        return Ok(());
    }

    // Settings from Cargo.toml when built by cargo-leptos; the defaults below make
    // the binary work also when built otherwise (e.g. cross-compiled for the Pi).
    let mut options = get_configuration(None)?.leptos_options;
    options.output_name = env!("CARGO_PKG_NAME").into();
    if let Some(port) = args.port {
        options.site_addr = SocketAddr::from(([0, 0, 0, 0], port));
    }
    if let Some(site) = args.site.or_else(site_next_to_exe) {
        options.site_root = site.to_string_lossy().into_owned().into();
    }

    spesa::db::init(&args.path)?;
    let changes = spesa::db::watch_changes(WATCH_INTERVAL);
    if let Some(login) = &args.alexa {
        spesa::alexa::spawn(login.clone(), Duration::from_secs(args.alexa_interval.max(5)))?;
        println!("Alexa:    {} (every {} s)", login.display(), args.alexa_interval.max(5));
    }
    let telegram = if args.telegram {
        let config = args.path.join("config.ini");
        let telegram = spesa::notify::Telegram::load(&config)?;
        println!("Telegram: {}", config.display());
        Some(telegram)
    } else {
        None
    };
    if let Some(file) = &args.backup_status {
        println!("Backup:   {} (max {} h)", file.display(), args.backup_max_age);
    }
    let alexa_announce = match (&args.alexa, &args.alexa_announce) {
        (Some(login), Some(names)) => {
            println!("Annuncio: su {names} (testo: ALEXA_TEXT in config.ini)");
            Some((login.clone(), names.clone()))
        }
        _ => None,
    };
    if telegram.is_some() || alexa_announce.is_some() || args.backup_status.is_some() {
        let config = spesa::notify::Config {
            data_dir: args.path.clone(),
            telegram,
            alexa_announce,
            backup_status: args.backup_status.clone(),
            backup_max_age: Duration::from_secs(args.backup_max_age * 3600),
            restore_test_status: args.backup_status.as_deref().map(spesa::notify::Config::restore_test_status_for),
            program_dir: std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)),
        };
        spesa::notify::spawn(config, changes.clone());
    }
    println!("Database: {}", spesa::db::db_path(&args.path).display());
    println!("Assets:   {}", options.site_root);

    let addr = options.site_addr;
    // JS/WASM/CSS served here and not by `file_and_error_handler`: that one drops
    // the request headers, so it never answers "304 Not Modified" and, with
    // `no_cache`, the browser would download the whole WASM at every page load.
    let pkg_dir = PathBuf::from(options.site_root.as_ref()).join(options.site_pkg_dir.as_ref());
    let pkg_url = format!("/{}", options.site_pkg_dir);
    let routes = generate_route_list(App);
    let app = Router::new()
        .route("/", get(|| async { Redirect::permanent("/spesa") }))
        .route(spesa::app::EVENTS_URL, get(move || {
            let changes = changes.clone();
            async move { db_events(changes) }
        }))
        .leptos_routes(&options, routes, {
            let options = options.clone();
            move || shell(options.clone())
        })
        .nest_service(&pkg_url, ServeDir::new(pkg_dir))
        .fallback(leptos_axum::file_and_error_handler(shell))
        .with_state(options)
        .layer(axum::middleware::map_response(no_cache));

    let listener = tokio::net::TcpListener::bind(addr).await?;
    println!("Listening on http://{addr}/spesa");
    axum::serve(listener, app.into_make_service()).await?;
    Ok(())
}
