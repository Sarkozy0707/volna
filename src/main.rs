#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use clap::Parser;
use std::path::PathBuf;

#[derive(Parser)]
#[command(version, about = "Volna — локальный P2P мессенджер")]
struct Args {
    /// Independent local profile; default: %LOCALAPPDATA%/Volna
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Preload the seeded voice room inside this window; does not join or capture
    #[arg(long, requires = "data_dir", conflicts_with = "headless")]
    open_voice: bool,
    /// TCP port (0 selects a free port)
    #[arg(long, default_value_t = 0)]
    port: u16,
    /// Run without a window (for scripted peer integration checks)
    #[arg(long)]
    headless: bool,
    /// JSON command script, one command per line on stdin (headless only)
    #[arg(long)]
    script: bool,
    /// Render this application's own UI to PNG and exit (visual smoke check)
    #[arg(long, conflicts_with = "headless")]
    screenshot: Option<PathBuf>,
    /// Reachable volunteer Volna peer (repeat for independent routes)
    #[arg(long)]
    relay:Vec<String>,
    /// Voluntarily forward encrypted connections for other peers
    #[arg(long,requires="data_dir")]
    relay_server:bool,
    /// Explicit externally reachable transport address advertised by this peer
    #[arg(long)]
    public_address:Vec<String>,
    #[arg(long)]
    no_mdns:bool,
    /// Diagnostic mode: peer-to-peer connections use circuit routes only
    #[arg(long)]
    relay_only:bool,
    /// Automatic internet carrier; local is an isolated verification mode
    #[arg(long,value_parser=["off","local","public"])]
    auto_network:Option<String>,
    /// Diagnostic: prove automatic internet using encrypted relay paths only
    #[arg(long)]
    auto_relay_only:bool,
}

fn main() {
    let args = Args::parse();
    let headless=args.headless;
    if let Err(error)=run(args) {
        eprintln!("{error:#}");
        if !headless { rfd::MessageDialog::new().set_title("Volna — ошибка запуска")
            .set_description(format!("{error:#}")).set_level(rfd::MessageLevel::Error).show(); }
        std::process::exit(1);
    }
}

fn run(args: Args) -> anyhow::Result<()> {
    let data_dir = args.data_dir.unwrap_or_else(|| {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".")).join("Volna")
    });
    let auto_mode=match args.auto_network.as_deref() {Some("public")=>volna::auto_transport::AutoMode::Public,Some("local")=>volna::auto_transport::AutoMode::Local,_=>volna::auto_transport::AutoMode::Disabled};
    let options=volna::network::Options {relays:args.relay,relay_server:args.relay_server,no_mdns:args.no_mdns,relay_only:args.relay_only,public_addresses:args.public_address,auto_mode,auto_override:args.auto_network.is_some(),auto_relay_only:args.auto_relay_only};
    let mut handle = volna::engine::start_with_options(data_dir.clone(), args.port,options)?;
    if args.headless { volna::engine::headless(handle, args.script) }
    else {
        // Store has created the profile. Child WebView storage must be absolute.
        let profile_dir=match std::fs::canonicalize(data_dir) {
            Ok(path)=>path,
            Err(error)=>{handle.shutdown();return Err(error.into());}
        };
        volna::ui::run(handle,args.screenshot,profile_dir,args.open_voice).map_err(|e| anyhow::anyhow!("{e}"))
    }
}
