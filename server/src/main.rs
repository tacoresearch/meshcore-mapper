//! meshcore-mapper command line: the same subcommands, arguments and output as the Python CLI,
//! plus `run` (logger + web server + static files and tiles in one process).

use std::io::BufRead;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use clap::{Parser, Subcommand, ValueEnum};
use log::error;

use meshcore_mapper::{auth, backup, link, listener, logging, pyfmt, report, store::Store, tools, web};

#[derive(Parser)]
#[command(name = "meshcore-mapper", version, about = "Log a MeshCore mesh and map its reach.")]
struct Cli {
    /// SQLite database
    #[arg(long, global = true, env = "MESHCORE_MAPPER_DB", default_value = "data/mesh.db")]
    db: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, ValueEnum)]
enum By {
    Distance,
    Hops,
}

#[derive(Clone, Copy, ValueEnum)]
enum NodeType {
    Chat,
    Repeater,
    Room,
    Sensor,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the logger and the web server (API, page, tiles) in one process
    Run {
        /// serial port, or ble:AA:BB:CC:DD:EE:FF for Bluetooth
        #[arg(long, env = "MESHCORE_MAPPER_PORT", default_value = "/dev/ttyACM0")]
        port: String,
        #[arg(long, default_value_t = 115200)]
        baud: u32,
        /// address to serve HTTP on
        #[arg(long, env = "MESHCORE_MAPPER_LISTEN", default_value = "0.0.0.0:80")]
        listen: String,
        /// folder with the web page
        #[arg(long, env = "MESHCORE_MAPPER_WEB_DIR", default_value = "/opt/meshcore-mapper/web")]
        web_dir: PathBuf,
        /// folder with basemap tiles, fonts, sprites (served under /tiles/)
        #[arg(long, env = "MESHCORE_MAPPER_TILES_DIR", default_value = "/var/lib/meshcore-mapper/tiles")]
        tiles_dir: PathBuf,
    },
    /// connect to the radio and log forever
    Listen {
        /// serial port, or ble:AA:BB:CC:DD:EE:FF for Bluetooth
        #[arg(long, env = "MESHCORE_MAPPER_PORT", default_value = "/dev/ttyACM0")]
        port: String,
        #[arg(long, default_value_t = 115200)]
        baud: u32,
    },
    /// load a capture file made by tools/capture_raw.py
    Replay { file: PathBuf },
    /// set the listening location used for distances
    SetHome {
        #[arg(allow_negative_numbers = true)]
        lat: f64,
        #[arg(allow_negative_numbers = true)]
        lon: f64,
    },
    /// furthest nodes heard
    Reach {
        #[arg(short = 'n', long, default_value_t = 25)]
        limit: usize,
        #[arg(long, value_enum, default_value = "distance")]
        by: By,
        #[arg(long = "type", value_enum)]
        node_type: Option<NodeType>,
    },
    /// every route seen to a node
    Paths {
        /// name fragment or pubkey prefix
        node: String,
    },
    /// overview of what has been collected
    Summary,
    /// serve the map API (and, for development, the page and tiles)
    Web {
        #[arg(long, default_value = "127.0.0.1")]
        host: String,
        #[arg(long, default_value_t = 8081)]
        port: u16,
        /// serve the map page from this folder
        #[arg(long = "static")]
        static_dir: Option<PathBuf>,
        /// serve basemap tiles/fonts/sprites from this folder
        #[arg(long = "tiles")]
        tiles: Option<PathBuf>,
    },
    /// write a consistent copy of the database (safe while the listener runs)
    Backup {
        /// backup file; ends in .gz to compress
        out: PathBuf,
    },
    /// check a database or backup is intact; exit 1 if not
    Verify { file: PathBuf },
    /// web login back to the default password (must be changed at next login); ends all sessions
    ResetPassword,
    /// build a database of made-up DEMO nodes for developing the map without a radio
    DemoDb {
        #[arg(default_value = "data/demo.db")]
        out: PathBuf,
    },
    /// record every frame the radio sends, as JSON lines that `replay` reads
    Capture {
        /// serial port, or ble:AA:BB:CC:DD:EE:FF for Bluetooth
        #[arg(long, env = "MESHCORE_MAPPER_PORT", default_value = "/dev/ttyACM0")]
        port: String,
        /// capture file (appended to)
        out: PathBuf,
        #[arg(long, default_value_t = 115200)]
        baud: u32,
        #[arg(long, default_value_t = 10.0)]
        minutes: f64,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    logging::init();
    match real_main(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("Error: {e:#}");
            ExitCode::from(1)
        }
    }
}

/// A future that resolves on SIGTERM or Ctrl-C.
async fn stop_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        tokio::select! {
            _ = term.recv() => {}
            _ = tokio::signal::ctrl_c() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// How long a stop request waits for the radio link to close before the process exits anyway.
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread().enable_all().build()?)
}

/// The logger loop on its own thread; returns when `stop` is set (or the database cannot be opened).
fn spawn_listener(db: PathBuf, port: String, baud: u32, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<anyhow::Result<()>> {
    std::thread::Builder::new()
        .name("listener".into())
        .spawn(move || {
            let store = Store::open(&db)?;
            let r = listener::run(&port, &store, &mut |p: &str| link::open_link(p, baud), 5.0, stop.clone());
            stop.store(true, Ordering::SeqCst);
            r
        })
        .expect("listener thread")
}

fn real_main(cli: Cli) -> anyhow::Result<ExitCode> {
    // These must not create or touch a database as a side effect.
    match &cli.cmd {
        Cmd::DemoDb { out } => {
            // demo_db.py prints only its summary line (the handler's log lines stay quiet)
            log::set_max_level(log::LevelFilter::Warn);
            let now = std::env::var("MESHCORE_MAPPER_DEMO_NOW") // fixed clock, for parity checks only
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or_else(|| meshcore_mapper::store::now() as i64);
            println!("{}", tools::demo_db(out, now)?);
            return Ok(ExitCode::SUCCESS);
        }
        Cmd::Capture { port, out, baud, minutes } => {
            let stop = Arc::new(AtomicBool::new(false));
            let rt = runtime()?;
            let s2 = stop.clone();
            rt.spawn(async move {
                stop_signal().await;
                s2.store(true, Ordering::SeqCst);
            });
            let mut link = link::open_link(port, *baud)?;
            let dur = std::time::Duration::from_secs_f64(minutes.max(0.0) * 60.0);
            let n = tools::capture(link.as_mut(), out, dur, &meshcore_mapper::store::now, &|| stop.load(Ordering::SeqCst));
            link.close();
            let n = n?;
            eprintln!("captured {n} frames");
            return Ok(ExitCode::SUCCESS);
        }
        Cmd::Backup { out } => {
            return Ok(match backup::backup_db(&cli.db, out) {
                Ok(info) => {
                    println!("{}", backup::format_info(&info));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("backup FAILED: {e}");
                    ExitCode::from(1)
                }
            });
        }
        Cmd::Verify { file } => {
            return Ok(match backup::verify_db(file) {
                Ok(info) => {
                    println!("{}", backup::format_info(&info));
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("verify FAILED: {e}");
                    ExitCode::from(1)
                }
            });
        }
        _ => {}
    }

    match cli.cmd {
        Cmd::Run { port, baud, listen, web_dir, tiles_dir } => {
            Store::open(&cli.db)?; // create/migrate before both halves start
            let stop = Arc::new(AtomicBool::new(false));
            let th = spawn_listener(cli.db.clone(), port, baud, stop.clone());
            let rt = runtime()?;
            let stop2 = stop.clone();
            let served = rt.block_on(async move {
                let shutdown = async move {
                    let watch = async {
                        while !stop2.load(Ordering::SeqCst) {
                            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                        }
                    };
                    tokio::select! {
                        _ = stop_signal() => {}
                        _ = watch => {}
                    }
                    stop2.store(true, Ordering::SeqCst);
                };
                web::server::serve(&listen, cli.db.clone(), Some(web_dir), Some(tiles_dir), shutdown).await
            });
            stop.store(true, Ordering::SeqCst);
            // The listener notices `stop` within a poll (0.2 s), but a Bluetooth connect in progress
            // can block longer: give it STOP_GRACE, then exit anyway (Python exits at once on SIGTERM).
            let end = std::time::Instant::now() + STOP_GRACE;
            while !th.is_finished() && std::time::Instant::now() < end {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if !th.is_finished() {
                served?;
                return Ok(ExitCode::SUCCESS);
            }
            let lr = th.join().unwrap_or_else(|_| Err(anyhow::anyhow!("listener thread panicked")));
            served?;
            if let Err(e) = lr {
                error!("listener stopped: {e:#}");
                return Ok(ExitCode::from(1));
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Listen { port, baud } => {
            let store = Store::open(&cli.db)?;
            let stop = Arc::new(AtomicBool::new(false));
            // systemd stops the service with SIGTERM: turn it into a normal exit so the radio
            // link is closed properly (a Bluetooth link left open keeps the radio "connected").
            let rt = runtime()?;
            let s2 = stop.clone();
            rt.spawn(async move {
                stop_signal().await;
                s2.store(true, Ordering::SeqCst);
                // see STOP_GRACE: do not hang in a Bluetooth connect
                tokio::time::sleep(STOP_GRACE).await;
                std::process::exit(0);
            });
            listener::run(&port, &store, &mut |p: &str| link::open_link(p, baud), 5.0, stop)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Web { host, port, static_dir, tiles } => {
            Store::open(&cli.db)?;
            let listen = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
            let rt = runtime()?;
            rt.block_on(web::server::serve(&listen, cli.db.clone(), static_dir, tiles, stop_signal()))?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Replay { file } => {
            let store = Store::open(&cli.db)?;
            let f = std::fs::File::open(&file)?;
            let lines = std::io::BufReader::new(f).lines().collect::<Result<Vec<_>, _>>()?;
            let stats = listener::replay(lines, &store)?;
            println!("{}", pyfmt::py_repr(&stats));
            Ok(ExitCode::SUCCESS)
        }
        Cmd::SetHome { lat, lon } => {
            if !report::valid_lat_lon(lat, lon) {
                eprintln!("error: latitude must be -90..90 and longitude -180..180 (e.g. 41.68 -72.94)");
                return Ok(ExitCode::from(2));
            }
            let store = Store::open(&cli.db)?;
            let v = format!("{},{}", pyfmt::float_repr(lat), pyfmt::float_repr(lon));
            store.set_meta("home", &v)?;
            println!("home set to {v}");
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Reach { limit, by, node_type } => {
            let store = Store::open(&cli.db)?;
            let t = node_type.map(|t| match t {
                NodeType::Chat => "chat",
                NodeType::Repeater => "repeater",
                NodeType::Room => "room",
                NodeType::Sensor => "sensor",
            });
            let by = match by {
                By::Distance => "distance",
                By::Hops => "hops",
            };
            let rows = report::reach(&store, limit, t, by)?;
            println!("{}", report::format_reach(&store, &rows)?);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Paths { node } => {
            let store = Store::open(&cli.db)?;
            let matches = store.find_nodes(&node)?;
            if matches.is_empty() {
                println!("no node matching {}", pyfmt::str_repr(&node));
                return Ok(ExitCode::from(1));
            }
            for (i, m) in matches.iter().take(5).enumerate() {
                if i > 0 {
                    println!();
                }
                let key = m.get("pubkey").and_then(|v| v.as_str()).unwrap_or("");
                println!("{}", report::format_paths(&store, key)?);
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Summary => {
            let store = Store::open(&cli.db)?;
            println!("{}", report::summary(&store)?);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::ResetPassword => {
            let store = Store::open(&cli.db)?;
            auth::reset_password(&store)?;
            println!(
                "web password reset to the default ({}); it must be changed at the next login",
                auth::DEFAULT_PASSWORD
            );
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Backup { .. } | Cmd::Verify { .. } | Cmd::DemoDb { .. } | Cmd::Capture { .. } => unreachable!(),
    }
}
