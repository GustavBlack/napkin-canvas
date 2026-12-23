//! `napkin`: one binary for the native canvas app, the local multi-agent server, the stdio MCP
//! bridge, the list of boards (`boards`), and headless tools (`shot`, `pdf`, `inspect`, `patch`,
//! `api`, `bench`).
//!
//! Every headless command renders in-process through the same engine the app uses (Blitz:
//! `stylo` + `taffy` + `parley`, painted by Skia), so a screenshot or PDF made here matches the
//! canvas pixel for pixel. Logs go to stderr; stdout carries only results (pure JSON-RPC for
//! `napkin mcp`, JSON for `--json`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use canvas_html::{
    ArtboardDoc, SourceMap, StylePatch, apply_patch, artboard_tree, content_revision,
    diagnose_overflows, find_element_by_selector, hit_test, hit_test_stack, inspect_elements,
    write_atomic,
};
use canvas_model::boards::{self, BoardList, BoardRecord, BoardSummary};
use canvas_model::{ByteSpan, ElementHit, Rect};
use canvas_render::ThemeMode;
use clap::{ArgGroup, Args, Parser, Subcommand};
use serde_json::{Value, json};

/// Default canvas server address (`napkin serve`, `napkin open`).
const DEFAULT_URL: &str = "http://127.0.0.1:4318";
/// Default design viewport in CSS px (16:9 slide).
const DEFAULT_WIDTH: u32 = 1920;
const DEFAULT_HEIGHT: u32 = 1080;
/// Screenshot scale bounds, matching `artboard.shot` on the server.
const MIN_SCALE: f32 = 0.1;
const MAX_SCALE: f32 = 4.0;
/// Largest viewport edge accepted from the command line (Metal's texture limit).
const MAX_EDGE: u32 = 16_384;

// =================================================================================================
// Command line
// =================================================================================================

#[derive(Debug, Parser)]
#[command(
    name = "napkin",
    version,
    about = "Native 120fps HTML/CSS/SVG design canvas for humans and coding agents",
    long_about = "Native 120fps HTML/CSS/SVG design canvas for humans and coding agents.\n\n\
                  Plain .html files on disk are the design. `napkin open` shows them on an infinite \
                  Metal canvas; agents edit the files directly or drive the board over MCP/HTTP.",
    propagate_version = true,
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Open the native app: on a folder of artboards, or on the home screen with your boards
    Open(OpenArgs),
    /// Run the headless collaboration server (HTTP + SSE) for agents
    Serve(ServeArgs),
    /// List the boards you have opened and where each one is saved
    Boards(BoardsArgs),
    /// Bridge MCP (JSON-RPC over stdin/stdout) to a running canvas server
    Mcp(McpArgs),
    /// Screenshot an artboard (or one element of it) to PNG
    Shot(ShotArgs),
    /// Export artboards to one multi-page vector PDF with selectable text
    Pdf(PdfArgs),
    /// Print an artboard's layout boxes, styles, spans, overflows and net failures as JSON (or a DOM tree with --tree)
    Inspect(InspectArgs),
    /// Surgically edit one element in place (minimal byte-range diff)
    Patch(PatchArgs),
    /// Call one server operation: POST {url}/api/{op}?project={project}
    Api(ApiArgs),
    /// Benchmark load, display lists, hot reload, hit-testing, PNG and PDF export
    Bench(BenchArgs),
}

#[derive(Debug, Args)]
struct OpenArgs {
    /// Folder of .html artboards to open (`.` for this one), or the name of a board on
    /// `napkin boards` [default: the home screen, which lists your boards]
    dir: Option<PathBuf>,
    /// Board (project) the folder's artboards are mirrored onto
    #[arg(long, default_value = "default", value_parser = parse_project, requires = "dir")]
    project: String,
    /// Address the embedded server listens on
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    /// Port the embedded server listens on
    #[arg(long, default_value_t = canvas_server::DEFAULT_PORT)]
    port: u16,
    /// Board data (board.json, media, exports) [default: <DIR>/.canvas-data]
    #[arg(long, value_name = "PATH", requires = "dir")]
    data_dir: Option<PathBuf>,
    /// Light theme
    #[arg(long, conflicts_with = "dark")]
    light: bool,
    /// Dark theme (the default for a board; the home screen follows the system)
    #[arg(long)]
    dark: bool,
}

#[cfg_attr(not(feature = "gui"), allow(dead_code))]
impl OpenArgs {
    /// The theme asked for, if one was.
    fn theme(&self) -> Option<ThemeMode> {
        match (self.light, self.dark) {
            (true, _) => Some(ThemeMode::Light),
            (_, true) => Some(ThemeMode::Dark),
            _ => None,
        }
    }
}

#[derive(Debug, Args)]
struct ServeArgs {
    /// Folder of .html artboards to watch and mirror onto the board
    dir: Option<PathBuf>,
    /// Address to listen on
    #[arg(long, env = "NAPKIN_HOST", default_value = "127.0.0.1")]
    host: String,
    /// Port to listen on (0 picks a free one)
    #[arg(long, env = "NAPKIN_PORT", default_value_t = canvas_server::DEFAULT_PORT)]
    port: u16,
    /// Board (project) the folder's artboards are mirrored onto
    #[arg(
        long,
        env = "NAPKIN_PROJECT",
        default_value = "default",
        value_parser = parse_project
    )]
    project: String,
    /// Board data (board.json, media, exports) [default: <DIR>/.canvas-data, else ./.canvas-data]
    #[arg(long, env = "NAPKIN_DATA_DIR", value_name = "PATH")]
    data_dir: Option<PathBuf>,
    /// Bearer token required for remote HTTP/SSE/Web UI requests
    #[arg(long, env = "NAPKIN_TOKEN", value_name = "TOKEN")]
    token: Option<String>,
    /// Allow binding a non-loopback address without --token (unsafe on public networks)
    #[arg(long, env = "NAPKIN_ALLOW_INSECURE_NO_AUTH")]
    allow_insecure_no_auth: bool,
    /// Extra CORS origins allowed to call the API (repeatable or comma-separated)
    #[arg(
        long = "allowed-origin",
        env = "NAPKIN_ALLOWED_ORIGINS",
        value_delimiter = ',',
        value_name = "ORIGIN"
    )]
    allowed_origins: Vec<String>,
    /// Public URL where this server is reachable (shown in the startup banner)
    #[arg(long, env = "NAPKIN_PUBLIC_URL", value_name = "URL")]
    public_url: Option<String>,
}

#[derive(Debug, Args)]
struct BoardsArgs {
    /// Look under DIR for boards and add the ones found [default: your home folder]
    #[arg(long, value_name = "DIR", num_args = 0..=1, default_missing_value = "~")]
    scan: Option<PathBuf>,
    /// Take a board off the list (its folder is not touched)
    #[arg(long, value_name = "FOLDER")]
    forget: Option<PathBuf>,
    /// Take every board whose folder is gone off the list
    #[arg(long)]
    prune: bool,
    /// Print the list as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct McpArgs {
    /// Canvas server to bridge to
    #[arg(long, env = "NAPKIN_URL", default_value = DEFAULT_URL)]
    url: String,
    /// Your display name on the board (live cursor, badges, claims, @Name tags)
    #[arg(long, env = "NAPKIN_AGENT", value_parser = parse_agent)]
    agent: Option<String>,
    /// Bearer token for authenticating with a remote canvas server
    #[arg(long, env = "NAPKIN_TOKEN", value_name = "TOKEN")]
    token: Option<String>,
}

#[derive(Debug, Args)]
struct ShotArgs {
    /// Artboard .html file
    file: PathBuf,
    /// Output PNG [default: <stem>.png in the current directory]
    #[arg(short, long, value_name = "PNG")]
    out: Option<PathBuf>,
    /// Viewport width in CSS px [default: declared viewport, or 1920]
    #[arg(long, value_parser = parse_edge)]
    width: Option<u32>,
    /// Viewport height in CSS px [default: declared viewport, or 1080]
    #[arg(long, value_parser = parse_edge)]
    height: Option<u32>,
    /// Device pixels per CSS pixel (0.1 to 4)
    #[arg(long, default_value_t = 1.0, value_parser = parse_scale)]
    scale: f32,
    /// Crop to the element matching this CSS selector
    #[arg(long, value_name = "CSS")]
    selector: Option<String>,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct PdfArgs {
    /// Artboard .html files and/or folders (folders export every artboard in natural order)
    #[arg(required = true, value_name = "INPUTS")]
    inputs: Vec<PathBuf>,
    /// Output PDF
    #[arg(short, long, value_name = "PDF")]
    out: PathBuf,
    /// Page width in CSS px [default: declared viewport, or 1920]
    #[arg(long, value_parser = parse_edge)]
    width: Option<u32>,
    /// Page height in CSS px [default: declared viewport, or 1080]
    #[arg(long, value_parser = parse_edge)]
    height: Option<u32>,
    /// PDF compression mode: original (default, current full-quality export), lossless (keep image data/resolution, dedup & compact streams; Quartz pixel-identical), or share (Lanczos3 photos to 2880×1620, optimized baseline JPEG q86 4:2:0; keeps QR/line art/masks/transparency)
    #[arg(long, default_value = "original", value_name = "MODE", value_parser = parse_pdf_compression)]
    compression: canvas_render::PdfCompression,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct InspectArgs {
    /// Artboard .html file
    file: PathBuf,
    /// Only elements matching this CSS selector
    #[arg(long, value_name = "CSS")]
    selector: Option<String>,
    /// Hit-test the element stack at this x (CSS px; needs --y)
    #[arg(long, requires = "y", allow_negative_numbers = true)]
    x: Option<f64>,
    /// Hit-test the element stack at this y (CSS px; needs --x)
    #[arg(long, requires = "x", allow_negative_numbers = true)]
    y: Option<f64>,
    /// Viewport width in CSS px [default: declared viewport, or 1920]
    #[arg(long, value_parser = parse_edge)]
    width: Option<u32>,
    /// Viewport height in CSS px [default: declared viewport, or 1080]
    #[arg(long, value_parser = parse_edge)]
    height: Option<u32>,
    /// Most elements to print
    #[arg(long, default_value_t = 100)]
    limit: usize,
    /// Print a compact indented DOM/layout hierarchy instead of JSON
    #[arg(long, conflicts_with_all = ["selector", "x", "y"])]
    tree: bool,
    /// Maximum DOM depth to include with --tree
    #[arg(long, value_name = "N", requires = "tree")]
    max_depth: Option<usize>,
}

#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("edit")
        .required(true)
        .multiple(true)
        .args(["text", "styles", "nudge", "resize", "hide", "show", "delete"])
))]
struct PatchArgs {
    /// Artboard .html file
    file: PathBuf,
    /// Element to edit (first match in source order)
    #[arg(long, value_name = "CSS")]
    selector: String,
    /// Replace the element's text
    #[arg(long, allow_hyphen_values = true)]
    text: Option<String>,
    /// Set an inline style, e.g. color=#ff5a1f (repeatable; `K=` or `K=null` removes it)
    #[arg(long = "style", value_name = "K=V", value_parser = parse_style, allow_hyphen_values = true)]
    styles: Vec<(String, Option<String>)>,
    /// Move by DX,DY CSS px (accumulates into transform: translate)
    #[arg(long, value_name = "DX,DY", value_parser = parse_nudge, allow_hyphen_values = true)]
    nudge: Option<[f64; 2]>,
    /// Set width and/or height in CSS px: W,H  W,  or  ,H
    #[arg(long, value_name = "W,H", value_parser = parse_resize, allow_hyphen_values = true)]
    resize: Option<[Option<f64>; 2]>,
    /// Hide the element (visibility: hidden)
    #[arg(long, conflicts_with = "show")]
    hide: bool,
    /// Show a hidden element
    #[arg(long)]
    show: bool,
    /// Remove the element from the file
    #[arg(long, conflicts_with_all = ["text", "styles", "nudge", "resize", "hide", "show"])]
    delete: bool,
    /// Print the diff without writing the file
    #[arg(long)]
    dry_run: bool,
    /// Print the result as JSON
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Args)]
struct ApiArgs {
    /// Operation, e.g. board.get, artboard.inspect, agent.claim (MCP names like board_get work too)
    op: String,
    /// JSON object body: inline, `-` for stdin, or `@file.json` [default: {}]
    #[arg(value_name = "JSON")]
    body: Option<String>,
    /// Canvas server
    #[arg(long, env = "NAPKIN_URL", default_value = DEFAULT_URL)]
    url: String,
    /// Board (project)
    #[arg(long, env = "NAPKIN_PROJECT", default_value = "default", value_parser = parse_project)]
    project: String,
    /// Your agent name (sent as X-Canvas-Agent)
    #[arg(long, env = "NAPKIN_AGENT", value_parser = parse_agent)]
    agent: Option<String>,
    /// Bearer token for authenticating with a remote canvas server
    #[arg(long, env = "NAPKIN_TOKEN", value_name = "TOKEN")]
    token: Option<String>,
    /// Print the JSON fields OP takes and exit, without calling the server
    #[arg(long)]
    fields: bool,
}

#[derive(Debug, Args)]
struct BenchArgs {
    /// Deck folder whose artboards are benchmarked
    #[arg(long, default_value = "examples/demo-deck")]
    deck: PathBuf,
    /// Deck size to simulate: the deck's slides are tiled in memory up to this many
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=500))]
    slides: u32,
    /// Frames in the camera pan/zoom sweep
    #[arg(long, default_value_t = 240)]
    frames: usize,
    /// Print the results as JSON
    #[arg(long)]
    json: bool,
}

// ----- value parsers ------------------------------------------------------------------------------

fn parse_project(s: &str) -> Result<String, String> {
    if canvas_mcp::tools::is_valid_project(s) {
        Ok(s.to_string())
    } else {
        Err("use 1-64 letters, digits, `_` or `-`".to_string())
    }
}

fn parse_agent(s: &str) -> Result<String, String> {
    if canvas_mcp::tools::is_valid_agent(s) {
        Ok(s.to_string())
    } else {
        Err("use 1-24 letters, digits, `_`, `.` or `-`, starting with a letter or digit (e.g. Claude, Codex-2)".to_string())
    }
}

fn parse_edge(s: &str) -> Result<u32, String> {
    let n: u32 = s
        .trim()
        .parse()
        .map_err(|_| format!("`{s}` is not a whole number of pixels"))?;
    if (1..=MAX_EDGE).contains(&n) {
        Ok(n)
    } else {
        Err(format!("must be between 1 and {MAX_EDGE}"))
    }
}

fn parse_scale(s: &str) -> Result<f32, String> {
    let scale: f32 = s
        .trim()
        .parse()
        .map_err(|_| format!("`{s}` is not a number"))?;
    if scale.is_finite() && (MIN_SCALE..=MAX_SCALE).contains(&scale) {
        Ok(scale)
    } else {
        Err(format!("must be between {MIN_SCALE} and {MAX_SCALE}"))
    }
}

fn parse_number(s: &str) -> Result<f64, String> {
    let v: f64 = s
        .trim()
        .trim_end_matches("px")
        .parse()
        .map_err(|_| format!("`{}` is not a number", s.trim()))?;
    if v.is_finite() {
        Ok(v)
    } else {
        Err(format!("`{}` is not a finite number", s.trim()))
    }
}

fn split_pair(s: &str) -> Result<(&str, &str), String> {
    s.split_once(',')
        .ok_or_else(|| format!("expected two comma-separated values, got `{s}`"))
}

fn parse_nudge(s: &str) -> Result<[f64; 2], String> {
    let (dx, dy) = split_pair(s)?;
    Ok([parse_number(dx)?, parse_number(dy)?])
}

fn parse_resize(s: &str) -> Result<[Option<f64>; 2], String> {
    let (w, h) = split_pair(s)?;
    let axis = |v: &str| -> Result<Option<f64>, String> {
        let v = v.trim();
        if v.is_empty() || v == "_" || v.eq_ignore_ascii_case("auto") {
            return Ok(None);
        }
        let n = parse_number(v)?;
        if n < 0.0 {
            return Err(format!("size `{v}` cannot be negative"));
        }
        Ok(Some(n))
    };
    let size = [axis(w)?, axis(h)?];
    if size == [None, None] {
        return Err("give a width, a height, or both (e.g. 640,360  640,  ,360)".to_string());
    }
    Ok(size)
}

fn parse_style(s: &str) -> Result<(String, Option<String>), String> {
    let (key, value) = s
        .split_once('=')
        .ok_or_else(|| format!("expected PROPERTY=VALUE, got `{s}`"))?;
    let key = key.trim();
    if key.is_empty() {
        return Err(format!("missing property name in `{s}`"));
    }
    let value = value.trim();
    let value = (!value.is_empty() && value != "null").then(|| value.to_string());
    Ok((key.to_string(), value))
}

// =================================================================================================
// Entry point
// =================================================================================================

/// A failure reported as `error: <message>` with exit code 1.
#[derive(Debug)]
struct Failure(String);

type CliResult<T = ()> = Result<T, Failure>;

fn fail(message: impl Into<String>) -> Failure {
    Failure(message.into())
}

/// Whether `exe` is the program inside a macOS app (`Name.app/Contents/MacOS/napkin`).
fn in_app_bundle(exe: &Path) -> bool {
    let mut up = exe.ancestors().skip(1);
    let mut is = |name: &str| up.next().and_then(Path::file_name) == Some(name.as_ref());
    is("MacOS")
        && is("Contents")
        && up
            .next()
            .and_then(Path::extension)
            .is_some_and(|ext| ext == "app")
}

/// The command line. Finder and the Dock start the app without arguments, and that means the
/// home screen; typed in a terminal, a bare `napkin` prints the help.
fn command_line(args: Vec<std::ffi::OsString>, exe: Option<&Path>) -> Vec<std::ffi::OsString> {
    if args.len() <= 1 && exe.is_some_and(in_app_bundle) {
        return vec!["napkin".into(), "open".into()];
    }
    args
}

fn main() -> ExitCode {
    let exe = std::env::current_exe().ok();
    let cli = Cli::parse_from(command_line(std::env::args_os().collect(), exe.as_deref()));
    let result = match cli.command {
        Command::Open(args) => run_open(args),
        Command::Serve(args) => run_serve(args),
        Command::Boards(args) => run_boards(args),
        Command::Mcp(args) => run_mcp(args),
        Command::Shot(args) => run_shot(args),
        Command::Pdf(args) => run_pdf(args),
        Command::Inspect(args) => run_inspect(args),
        Command::Patch(args) => run_patch(args),
        Command::Api(args) => run_api(args),
        Command::Bench(args) => run_bench(args),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure(message)) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Logs to stderr only. `NAPKIN_LOG` (or `RUST_LOG`) overrides `default`. Colour only when
/// `ansi` is allowed and stderr is a terminal (never in redirected logs).
fn init_tracing(default: &str, ansi: bool) {
    use std::io::IsTerminal as _;
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_env("NAPKIN_LOG")
        .or_else(|_| EnvFilter::try_from_default_env())
        .unwrap_or_else(|_| EnvFilter::new(default));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(ansi && std::io::stderr().is_terminal())
        .with_target(false)
        .try_init();
}

fn runtime(multi_thread: bool) -> CliResult<tokio::runtime::Runtime> {
    let mut builder = if multi_thread {
        tokio::runtime::Builder::new_multi_thread()
    } else {
        tokio::runtime::Builder::new_current_thread()
    };
    builder
        .enable_all()
        .build()
        .map_err(|e| fail(format!("cannot start the async runtime: {e}")))
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| display(path))
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    );
}

/// Canonical path of an existing directory.
fn existing_dir(dir: &Path) -> CliResult<PathBuf> {
    let canonical = std::fs::canonicalize(dir)
        .map_err(|e| fail(format!("cannot open folder {}: {e}", dir.display())))?;
    if !canonical.is_dir() {
        return Err(fail(format!("{} is not a folder", dir.display())));
    }
    Ok(canonical)
}

/// Canonical path of an existing file.
fn existing_file(file: &Path) -> CliResult<PathBuf> {
    let canonical = std::fs::canonicalize(file)
        .map_err(|e| fail(format!("cannot open {}: {e}", file.display())))?;
    if !canonical.is_file() {
        return Err(fail(format!("{} is not a file", file.display())));
    }
    Ok(canonical)
}

/// Loads an artboard (parse + style + layout), warning on stderr about missing sub-resources.
fn load_doc(file: &Path, viewport: [u32; 2]) -> CliResult<ArtboardDoc> {
    let doc = ArtboardDoc::from_file(file, viewport, 1.0)
        .map_err(|e| fail(format!("cannot load {}: {e}", file.display())))?;
    for failure in doc.net_failures() {
        eprintln!(
            "warning: {}: could not load {} ({})",
            file_name(file),
            failure.url,
            failure.reason
        );
    }
    Ok(doc)
}

// =================================================================================================
// open / serve / mcp
// =================================================================================================

fn normalize_optional(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn run_open(args: OpenArgs) -> CliResult {
    #[cfg(not(feature = "gui"))]
    {
        let _ = args;
        Err(fail(
            "napkin open requires the native GUI (built without the `gui` feature). On a VM/headless host, run `napkin serve --host 0.0.0.0 --token <TOKEN>` and open it in any browser.",
        ))
    }
    #[cfg(feature = "gui")]
    {
        init_tracing("warn,canvas_app=info,canvas_server=info", true);
        let mut args = args;
        let theme = args.theme();
        let Some(dir) = args.dir.take() else {
            return canvas_app::run_home(canvas_app::HomeConfig {
                host: args.host,
                port: args.port,
                theme,
            })
            .map_err(|e| fail(format!("the canvas app stopped: {e}")));
        };
        // `napkin open deck` opens ./deck when there is one, else the board called deck.
        let workspace = match existing_dir(&dir) {
            Ok(workspace) => workspace,
            Err(not_a_folder) => {
                let known = BoardList::for_user().map_or_else(Vec::new, |list| list.records());
                let Some(board) = board_named(&known, &dir)? else {
                    let Failure(reason) = not_a_folder;
                    return Err(fail(format!(
                        "{reason}\nIt is not the name of a board either. `napkin boards` lists yours."
                    )));
                };
                if args.data_dir.is_none() && board.has_custom_data_dir() {
                    args.data_dir = Some(board.data_dir);
                }
                if args.project == "default" {
                    args.project = board.project;
                }
                board.folder
            }
        };
        let data_dir = absolute(
            &args
                .data_dir
                .clone()
                .unwrap_or_else(|| workspace.join(boards::DATA_DIR_NAME)),
        );
        remember_board(&workspace, &data_dir, &args.project);
        eprintln!(
            "canvas: opening {} (project {}, server http://{}:{})",
            workspace.display(),
            args.project,
            args.host,
            args.port
        );
        canvas_app::run_app(canvas_app::AppConfig {
            workspace_dir: workspace,
            data_dir,
            project: args.project,
            host: args.host,
            port: args.port,
            theme: theme.unwrap_or_default(),
        })
        .map_err(|e| fail(format!("the canvas app stopped: {e}")))
    }
}

fn server_config(args: &ServeArgs) -> CliResult<canvas_server::ServerConfig> {
    let workspace = args.dir.as_deref().map(existing_dir).transpose()?;
    let data_dir = match (&args.data_dir, &workspace) {
        (Some(dir), _) => dir.clone(),
        (None, Some(workspace)) => workspace.join(".canvas-data"),
        (None, None) => PathBuf::from(".canvas-data"),
    };
    let token = normalize_optional(args.token.as_deref());
    let public_url = normalize_optional(args.public_url.as_deref())
        .map(|u| u.trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty());
    let allowed_origins = args
        .allowed_origins
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    Ok(canvas_server::ServerConfig {
        host: args.host.clone(),
        port: args.port,
        data_dir,
        workspace_dir: workspace,
        default_project: args.project.clone(),
        token,
        allow_insecure_no_auth: args.allow_insecure_no_auth,
        allowed_origins,
        public_url,
    })
}

fn run_serve(args: ServeArgs) -> CliResult {
    init_tracing("info", true);
    let config = server_config(&args)?;
    let rt = runtime(true)?;
    rt.block_on(async move {
        let handle = canvas_server::bind_server(config.clone())
            .await
            .map_err(|e| fail(format!("cannot start the server: {e}")))?;
        let url = handle.url();
        let data_dir = absolute(&config.data_dir);
        let folder = handle.state.workspace.clone().unwrap_or(data_dir.clone());
        remember_board(&folder, &data_dir, &config.default_project);
        let artboards = config
            .workspace_dir
            .as_ref()
            .map(|_| handle.state.discovered_artboards().len());
        println!("{}", serve_banner(&url, &config, artboards));
        let signal = handle.state.shutdown_signal();
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            () = signal => {}
        }
        eprintln!("canvas: shutting down");
        handle.shutdown().await;
        Ok(())
    })
}

/// What `napkin serve` prints once it is listening: address, auth mode, workspace and how to connect.
/// Never prints the actual bearer token value.
fn serve_banner(
    url: &str,
    config: &canvas_server::ServerConfig,
    artboards: Option<usize>,
) -> String {
    let web_url = config
        .public_url
        .as_deref()
        .map(|u| u.trim().trim_end_matches('/'))
        .filter(|u| !u.is_empty())
        .unwrap_or(url);
    let has_token = config
        .token
        .as_deref()
        .is_some_and(|t| !t.trim().is_empty());
    let auth_mode = if has_token {
        "bearer token enabled (token hidden)"
    } else if config.allow_insecure_no_auth {
        "disabled (--allow-insecure-no-auth)"
    } else {
        "local loopback mode (no token)"
    };

    let mut out = String::new();
    let _ = writeln!(
        out,
        "canvas server  {url}   project {}",
        config.default_project
    );
    let _ = writeln!(out, "  web ui       {web_url}");
    let _ = writeln!(out, "  auth         {auth_mode}");
    if let Some(dir) = &config.workspace_dir {
        let count = artboards.unwrap_or(0);
        let plural = if count == 1 { "" } else { "s" };
        let _ = writeln!(
            out,
            "  workspace    {} ({count} artboard{plural})",
            dir.display()
        );
    }
    let _ = writeln!(out, "  data         {}", config.data_dir.display());
    let url_flag = if web_url == DEFAULT_URL {
        String::new()
    } else {
        format!(" --url {web_url}")
    };
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "Connect agents over MCP (each with its own --agent name):"
    );
    if has_token {
        let _ = writeln!(
            out,
            "  remote:      NAPKIN_URL={web_url} NAPKIN_TOKEN=<TOKEN> napkin mcp --agent Claude"
        );
        let _ = writeln!(
            out,
            "  claude mcp add canvas -e NAPKIN_URL={web_url} -e NAPKIN_TOKEN=<TOKEN> -- napkin mcp --agent Claude"
        );
        let _ = writeln!(
            out,
            "  codex mcp add napkin --env NAPKIN_URL={web_url} --env NAPKIN_TOKEN=<TOKEN> -- napkin mcp --agent Codex"
        );
        let _ = writeln!(
            out,
            "  any client:  {{\"command\": \"napkin\", \"args\": [\"mcp\", \"--agent\", \"Cursor\"], \"env\": {{\"NAPKIN_URL\": \"{web_url}\", \"NAPKIN_TOKEN\": \"<TOKEN>\"}}}}"
        );
        let _ = writeln!(
            out,
            "Or plain HTTP:  NAPKIN_TOKEN=<TOKEN> napkin api board.get --url {web_url}"
        );
    } else {
        let _ = writeln!(
            out,
            "  claude mcp add napkin -- napkin mcp{url_flag} --agent Claude"
        );
        let _ = writeln!(
            out,
            "  codex mcp add napkin -- napkin mcp{url_flag} --agent Codex"
        );
        let _ = writeln!(
            out,
            "  remote:      NAPKIN_URL={web_url} NAPKIN_TOKEN=<TOKEN> napkin mcp"
        );
        let _ = writeln!(
            out,
            "  any client:  {{\"command\": \"napkin\", \"args\": [\"mcp\", \"--agent\", \"Cursor\"], \"env\": {{\"NAPKIN_URL\": \"{web_url}\"}}}}"
        );
        let _ = writeln!(out, "Or plain HTTP:  napkin api board.get --url {web_url}");
    }
    let _ = write!(out, "Ctrl+C to stop.");
    out
}

// =================================================================================================
// boards
// =================================================================================================

/// How many folders down `napkin boards --scan` looks.
const SCAN_DEPTH: usize = 8;

fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Puts a board that was just opened on the list. The board works the same without it, so a
/// list that cannot be written is only logged.
fn remember_board(folder: &Path, data_dir: &Path, project: &str) {
    let Some(list) = BoardList::for_user() else {
        return;
    };
    if let Err(error) = list.note_opened(folder, data_dir, project) {
        tracing::debug!(%error, file = %list.file().display(), "board not added to the list");
    }
}

/// The board on the list that `name` means: a bare name (no folders in it) matching one
/// board's folder name, whatever the case. `None` when no board has that name.
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
fn board_named(known: &[BoardRecord], name: &Path) -> CliResult<Option<BoardRecord>> {
    let mut parts = name.components();
    let (Some(std::path::Component::Normal(wanted)), None) = (parts.next(), parts.next()) else {
        return Ok(None);
    };
    let wanted = wanted.to_string_lossy().to_lowercase();
    let mut matches = known
        .iter()
        .filter(|board| board.name().to_lowercase() == wanted && board.folder.is_dir());
    let Some(first) = matches.next() else {
        return Ok(None);
    };
    let others: Vec<&BoardRecord> = matches.collect();
    if others.is_empty() {
        return Ok(Some(first.clone()));
    }
    let mut message = format!(
        "{} boards are called {}; open one by its folder:",
        others.len() + 1,
        name.display()
    );
    for board in std::iter::once(first).chain(others) {
        let _ = write!(
            message,
            "\n  napkin open {:?}",
            boards::display_path(&board.folder)
        );
    }
    Err(fail(message))
}

fn board_json(board: &BoardSummary) -> Value {
    json!({
        "name": board.name,
        "folder": board.record.folder,
        "dataDir": board.record.data_dir,
        "project": board.record.project,
        "projects": board.projects,
        "exists": board.exists,
        "artboards": board.artboards,
        "cards": board.cards,
        "openedMs": board.record.opened_ms,
        "opens": board.record.opens,
        "changedMs": board.changed_ms,
    })
}

/// What `napkin boards` prints: each board's name, what is in it and when it was opened,
/// with its folder on the line below.
fn boards_report(boards: &[BoardSummary], list_file: &Path, now_ms: u64) -> String {
    let mut out = String::new();
    if boards.is_empty() {
        let _ = writeln!(out, "No boards yet.");
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "Open a folder of .html artboards:  napkin open <folder>"
        );
        let _ = writeln!(
            out,
            "Find boards you already have:      napkin boards --scan"
        );
        return out;
    }
    let plural = if boards.len() == 1 { "" } else { "s" };
    let _ = writeln!(
        out,
        "{} board{plural}, most recently opened first",
        boards.len()
    );
    let width = boards
        .iter()
        .map(|b| b.name.chars().count())
        .max()
        .unwrap_or(0)
        .min(40);
    for board in boards {
        let _ = writeln!(out);
        let _ = writeln!(out, "  {:<width$}   {}", board.name, board.detail(now_ms));
        let _ = writeln!(out, "  {}", boards::display_path(&board.record.folder));
        if board.record.has_custom_data_dir() {
            let _ = writeln!(
                out,
                "  data in {}",
                boards::display_path(&board.record.data_dir)
            );
        }
        if board.projects.len() > 1 {
            let _ = writeln!(out, "  projects: {}", board.projects.join(", "));
        }
    }
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "Open one:   napkin open <folder>   (or by name: napkin open {:?})",
        boards[0].name
    );
    if boards.iter().any(|b| !b.exists) {
        let _ = writeln!(
            out,
            "Tidy up:    napkin boards --prune   (drops the ones whose folder is gone)"
        );
    }
    let _ = writeln!(out, "This list:  {}", boards::display_path(list_file));
    out
}

fn run_boards(args: BoardsArgs) -> CliResult {
    let list = BoardList::for_user().ok_or_else(|| {
        fail("there is no home folder to keep the list of boards in; set NAPKIN_HOME")
    })?;
    let cannot_write =
        |e: std::io::Error| fail(format!("cannot write {}: {e}", list.file().display()));
    // What was done to the list, said before it (on stderr, so `--json` stays pure JSON).
    let mut done = Vec::new();

    if let Some(folder) = &args.forget {
        // The folder may be gone, so it cannot be made canonical: try it both ways.
        let as_given = absolute(folder);
        let canonical = std::fs::canonicalize(folder).unwrap_or_else(|_| as_given.clone());
        let forgotten = list.forget(&canonical).map_err(cannot_write)?
            || list.forget(&as_given).map_err(cannot_write)?;
        if !forgotten {
            return Err(fail(format!("{} is not on the list", folder.display())));
        }
        done.push(format!(
            "Took {} off the list. The folder was not touched.",
            boards::display_path(&as_given)
        ));
    }
    if args.prune {
        let gone = list.forget_missing().map_err(cannot_write)?;
        done.push(match gone.len() {
            0 => "Every board's folder is still there.".to_owned(),
            1 => "Took 1 board whose folder is gone off the list.".to_owned(),
            n => format!("Took {n} boards whose folders are gone off the list."),
        });
    }
    if let Some(root) = &args.scan {
        let root = if root == Path::new("~") {
            boards::home_dir().ok_or_else(|| {
                fail("there is no home folder to look in; pass a folder to --scan")
            })?
        } else {
            existing_dir(root)?
        };
        let found = boards::find_boards(&root, SCAN_DEPTH);
        let mut new = 0;
        for folder in &found {
            // The list holds folders the way the system names them, as `napkin open` does.
            let folder = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.clone());
            new += usize::from(list.add_found(&folder).map_err(cannot_write)?);
        }
        let plural = if found.len() == 1 { "" } else { "s" };
        done.push(format!(
            "Found {} board{plural} under {} ({new} new).",
            found.len(),
            boards::display_path(&root)
        ));
    }
    for line in &done {
        eprintln!("{line}");
    }
    if !done.is_empty() && !args.json {
        eprintln!();
    }

    let summaries: Vec<BoardSummary> = list.records().into_iter().map(boards::summarize).collect();
    if args.json {
        print_json(&json!({
            "file": list.file(),
            "boards": summaries.iter().map(board_json).collect::<Vec<_>>(),
        }));
    } else {
        print!(
            "{}",
            boards_report(&summaries, list.file(), canvas_model::now_ms())
        );
    }
    Ok(())
}

fn run_mcp(args: McpArgs) -> CliResult {
    // stdout is the JSON-RPC channel: everything human-readable goes to stderr, without colour.
    init_tracing("warn", false);
    let token = normalize_optional(args.token.as_deref());
    let rt = runtime(true)?;
    rt.block_on(canvas_mcp::run_stdio_with_token(
        args.url, args.agent, token,
    ))
    .map_err(|e| fail(format!("MCP bridge stopped: {e}")))
}

// =================================================================================================
// shot
// =================================================================================================

/// `rect` clipped to the viewport and snapped out to whole CSS pixels (as `artboard.shot` does).
fn crop_rect(rect: Rect, viewport: [u32; 2]) -> Option<Rect> {
    let (vw, vh) = (f64::from(viewport[0]), f64::from(viewport[1]));
    if !(rect.x.is_finite() && rect.y.is_finite() && rect.w.is_finite() && rect.h.is_finite()) {
        return None;
    }
    let x0 = rect.x.max(0.0).floor();
    let y0 = rect.y.max(0.0).floor();
    let x1 = rect.right().min(vw).ceil();
    let y1 = rect.bottom().min(vh).ceil();
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn default_png_path(file: &Path) -> PathBuf {
    let stem = file
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "artboard".to_string());
    PathBuf::from(format!("{stem}.png"))
}

fn resolve_file_viewport(file: &Path, width: Option<u32>, height: Option<u32>) -> [u32; 2] {
    if let (Some(w), Some(h)) = (width, height) {
        return [w, h];
    }
    let detected = canvas_watch::detect_viewport(file).unwrap_or([DEFAULT_WIDTH, DEFAULT_HEIGHT]);
    [
        width.unwrap_or(detected[0]).clamp(1, MAX_EDGE),
        height.unwrap_or(detected[1]).clamp(1, MAX_EDGE),
    ]
}

fn run_shot(args: ShotArgs) -> CliResult {
    init_tracing("warn", true);
    let started = Instant::now();
    let file = existing_file(&args.file)?;
    let out = args.out.clone().unwrap_or_else(|| default_png_path(&file));
    let viewport = resolve_file_viewport(&file, args.width, args.height);
    let mut doc = load_doc(&file, viewport)?;
    let load_ms = ms(started.elapsed());

    let selector = args
        .selector
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let crop = match selector {
        Some(selector) => {
            let element = find_element_by_selector(&doc, selector).ok_or_else(|| {
                fail(format!(
                    "no element matches `{selector}` in {}",
                    file_name(&file)
                ))
            })?;
            Some(crop_rect(element.rect, doc.viewport).ok_or_else(|| {
                fail(format!(
                    "`{selector}` has no visible box inside the {}x{} viewport",
                    doc.viewport[0], doc.viewport[1]
                ))
            })?)
        }
        None => None,
    };

    let render_started = Instant::now();
    let shot = canvas_render::render_artboard_png(&mut doc, args.scale, crop)
        .map_err(|e| fail(format!("rendering {} failed: {e}", file_name(&file))))?;
    let render_ms = ms(render_started.elapsed());
    canvas_render::write_bytes_atomic(&out, &shot.png)
        .map_err(|e| fail(format!("cannot write {}: {e}", out.display())))?;
    let total_ms = ms(started.elapsed());

    if args.json {
        print_json(&json!({
            "out": display(&out),
            "file": display(&file),
            "width": shot.width,
            "height": shot.height,
            "scale": args.scale,
            "viewport": doc.viewport,
            "selector": selector,
            "crop": crop,
            "bytes": shot.png.len(),
            "revision": doc.revision,
            "loadMs": round2(load_ms),
            "renderMs": round2(render_ms),
            "totalMs": round2(total_ms),
        }));
    } else {
        let target = selector.map(|s| format!(" {s}")).unwrap_or_default();
        println!(
            "{}{target} -> {}  {}x{} @{}x  {}",
            file_name(&file),
            out.display(),
            shot.width,
            shot.height,
            args.scale,
            human_bytes(shot.png.len() as u64)
        );
        println!("  render {render_ms:.1} ms · load {load_ms:.1} ms · total {total_ms:.1} ms");
    }
    Ok(())
}

// =================================================================================================
// pdf
// =================================================================================================

/// One page to export: the file and the viewport it is laid out at.
#[derive(Debug, Clone, PartialEq)]
struct PdfPage {
    path: PathBuf,
    viewport: [u32; 2],
}

/// Expands files and folders into pages. Folders contribute every discovered artboard in natural
/// order at its declared viewport; `--width` / `--height` override either axis everywhere.
fn collect_pdf_pages(
    inputs: &[PathBuf],
    width: Option<u32>,
    height: Option<u32>,
) -> CliResult<Vec<PdfPage>> {
    let size = |declared: [u32; 2]| [width.unwrap_or(declared[0]), height.unwrap_or(declared[1])];
    let mut pages = Vec::new();
    for input in inputs {
        let meta = std::fs::metadata(input)
            .map_err(|e| fail(format!("cannot open {}: {e}", input.display())))?;
        if meta.is_dir() {
            let found = canvas_watch::discover_artboards(input)
                .map_err(|e| fail(format!("cannot scan {}: {e}", input.display())))?;
            if found.is_empty() {
                return Err(fail(format!("no .html artboards in {}", input.display())));
            }
            pages.extend(found.into_iter().map(|board| PdfPage {
                path: board.path,
                viewport: size(board.viewport),
            }));
        } else {
            let path = existing_file(input)?;
            let viewport = resolve_file_viewport(&path, width, height);
            pages.push(PdfPage { path, viewport });
        }
    }
    Ok(pages)
}

fn run_pdf(args: PdfArgs) -> CliResult {
    init_tracing("warn", true);
    let started = Instant::now();
    let pages = collect_pdf_pages(&args.inputs, args.width, args.height)?;
    let mut docs = pages
        .iter()
        .map(|page| load_doc(&page.path, page.viewport))
        .collect::<CliResult<Vec<_>>>()?;
    let load_ms = ms(started.elapsed());

    let render_started = Instant::now();
    let mut refs: Vec<&mut ArtboardDoc> = docs.iter_mut().collect();
    let count = canvas_render::export_deck_pdf_with(&mut refs, &args.out, args.compression)
        .map_err(|e| fail(format!("exporting {} failed: {e}", args.out.display())))?;
    let render_ms = ms(render_started.elapsed());
    let bytes = std::fs::metadata(&args.out).map(|m| m.len()).unwrap_or(0);
    let total_ms = ms(started.elapsed());

    if args.json {
        print_json(&json!({
            "out": display(&args.out),
            "pages": count,
            "bytes": bytes,
            "compression": args.compression.as_str(),
            "compressionLabel": args.compression.label(),
            "files": pages.iter().map(|p| display(&p.path)).collect::<Vec<_>>(),
            "loadMs": round2(load_ms),
            "renderMs": round2(render_ms),
            "totalMs": round2(total_ms),
        }));
    } else {
        let plural = if count == 1 { "" } else { "s" };
        println!(
            "{} -> {count} page{plural}, {} ({})",
            args.out.display(),
            human_bytes(bytes),
            args.compression.as_str()
        );
        println!(
            "  export {render_ms:.1} ms ({:.1} ms/page) · load {load_ms:.1} ms · total {total_ms:.1} ms",
            render_ms / count.max(1) as f64
        );
    }
    Ok(())
}

// =================================================================================================
// inspect
// =================================================================================================

fn parse_pdf_compression(raw: &str) -> Result<canvas_render::PdfCompression, String> {
    raw.parse()
}

fn span_key(span: ByteSpan) -> (usize, usize) {
    (span.start, span.end)
}

/// Source spans of every element matching `selector` (source map first, then the DOM engine).
fn matching_spans(doc: &ArtboardDoc, selector: &str) -> Vec<(usize, usize)> {
    let mut spans: Vec<(usize, usize)> = doc
        .source_map
        .select_all(selector)
        .iter()
        .map(|el| span_key(el.byte_span))
        .collect();
    if spans.is_empty()
        && let Some(found) = find_element_by_selector(doc, selector)
    {
        spans.push(span_key(found.byte_span));
    }
    spans
}

fn inspect_output(
    doc: &ArtboardDoc,
    file: &Path,
    selector: Option<&str>,
    point: Option<(f64, f64)>,
    limit: usize,
) -> Value {
    let selector = selector.map(str::trim).filter(|s| !s.is_empty());
    let keep = |elements: &mut Vec<ElementHit>, selector: Option<&str>| {
        if let Some(selector) = selector {
            let wanted = matching_spans(doc, selector);
            elements.retain(|el| wanted.contains(&span_key(el.byte_span)));
        }
    };
    let (mut elements, hit) = match point {
        Some((x, y)) => {
            let mut stack = hit_test_stack(doc, x, y);
            keep(&mut stack, selector);
            (stack, hit_test(doc, x, y))
        }
        None => {
            let mut all = inspect_elements(doc);
            keep(&mut all, selector);
            if all.is_empty()
                && let Some(found) = selector.and_then(|s| find_element_by_selector(doc, s))
            {
                all.push(found);
            }
            (all, None)
        }
    };
    let total = elements.len();
    elements.truncate(limit.max(1));
    let overflows = diagnose_overflows(doc);
    let net_failures = doc.net_failures();
    json!({
        "file": display(file),
        "revision": doc.revision,
        "viewport": doc.viewport,
        "title": doc.title(),
        "selector": selector,
        "point": point.map(|(x, y)| json!({ "x": x, "y": y })),
        "hit": hit,
        "total": total,
        "truncated": total > elements.len(),
        "elements": elements,
        "overflows": overflows,
        "netFailures": net_failures,
    })
}

fn run_inspect(args: InspectArgs) -> CliResult {
    init_tracing("warn", true);
    let file = existing_file(&args.file)?;
    let viewport = resolve_file_viewport(&file, args.width, args.height);
    let doc = load_doc(&file, viewport)?;
    if args.tree {
        println!("{}", artboard_tree(&doc, args.max_depth));
        return Ok(());
    }
    let point = args.x.zip(args.y);
    print_json(&inspect_output(
        &doc,
        &file,
        args.selector.as_deref(),
        point,
        args.limit,
    ));
    Ok(())
}

// =================================================================================================
// patch
// =================================================================================================

fn style_patch(args: &PatchArgs) -> StylePatch {
    let styles: BTreeMap<String, Option<String>> = args.styles.iter().cloned().collect();
    StylePatch {
        selector: Some(args.selector.trim().to_string()),
        byte_span: None,
        text: args.text.clone(),
        styles: (!styles.is_empty()).then_some(styles),
        nudge: args.nudge,
        resize: args.resize,
        visible: if args.hide {
            Some(false)
        } else if args.show {
            Some(true)
        } else {
            None
        },
        delete: args.delete.then_some(true),
    }
}

/// The whole source lines touched by `span`: `(first line number, text)`.
fn span_lines(html: &str, span: ByteSpan) -> (usize, &str) {
    let start = span.start.min(html.len());
    let end = span.end.clamp(start, html.len());
    let line_start = html[..start].rfind('\n').map_or(0, |i| i + 1);
    let line_end = html[end..].find('\n').map_or(html.len(), |i| end + i);
    (
        SourceMap::line_of_offset(html, line_start),
        &html[line_start..line_end],
    )
}

/// A compact line diff of one patch: the touched lines before (`-`) and after (`+`).
fn render_diff(before: &str, old: ByteSpan, after: &str, new: ByteSpan) -> String {
    const MAX_LINES: usize = 12;
    let mut out = String::new();
    for (sign, (first, text)) in [
        ('-', span_lines(before, old)),
        ('+', span_lines(after, new)),
    ] {
        let lines: Vec<&str> = text.split('\n').collect();
        for (i, line) in lines.iter().take(MAX_LINES).enumerate() {
            let _ = writeln!(out, "{sign}{:>5} | {line}", first + i);
        }
        if lines.len() > MAX_LINES {
            let _ = writeln!(out, "{sign}      … {} more lines", lines.len() - MAX_LINES);
        }
    }
    out
}

fn short(revision: &str) -> &str {
    revision.get(..12).unwrap_or(revision)
}

fn run_patch(args: PatchArgs) -> CliResult {
    init_tracing("warn", true);
    let file = existing_file(&args.file)?;
    let html = std::fs::read_to_string(&file)
        .map_err(|e| fail(format!("cannot read {}: {e}", file.display())))?;
    let previous = content_revision(&html);
    let patch = style_patch(&args);
    let result =
        apply_patch(&html, &patch).map_err(|e| fail(format!("{}: {e}", file_name(&file))))?;
    let written = result.changed && !args.dry_run;
    let revision = if written {
        write_atomic(&file, &result.html)
            .map_err(|e| fail(format!("cannot write {}: {e}", file.display())))?
    } else if result.changed {
        content_revision(&result.html)
    } else {
        previous.clone()
    };
    let line = SourceMap::line_of_offset(&result.html, result.new_span.start);
    let before = &html[result.old_span.start..result.old_span.end];
    let after = &result.html[result.new_span.start..result.new_span.end];

    if args.json {
        print_json(&json!({
            "file": display(&file),
            "selector": patch.selector,
            "changed": result.changed,
            "written": written,
            "dryRun": args.dry_run,
            "line": line,
            "revision": revision,
            "previousRevision": previous,
            "oldSpan": result.old_span,
            "newSpan": result.new_span,
            "before": before,
            "after": after,
            "deleted": args.delete && result.changed,
        }));
        return Ok(());
    }
    if !result.changed {
        println!(
            "{}:{line}  unchanged (already up to date)",
            file_name(&file)
        );
        return Ok(());
    }
    let verb = if args.dry_run {
        "would patch"
    } else {
        "patched"
    };
    println!(
        "{verb} {}:{line}  bytes {}..{} -> {}..{}",
        file_name(&file),
        result.old_span.start,
        result.old_span.end,
        result.new_span.start,
        result.new_span.end
    );
    print!(
        "{}",
        render_diff(&html, result.old_span, &result.html, result.new_span)
    );
    if written {
        println!("revision {} -> {}", short(&previous), short(&revision));
    }
    Ok(())
}

// =================================================================================================
// api
// =================================================================================================

/// `board.get` stays as is; MCP tool names (`board_get`) map to their operation.
fn normalize_op(op: &str) -> CliResult<String> {
    let op = op.trim().trim_start_matches('/');
    let op = op.strip_prefix("api/").unwrap_or(op);
    if let Some(mapped) = canvas_mcp::tool_to_op(op) {
        return Ok(mapped.to_string());
    }
    let valid = !op.is_empty()
        && op
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    if valid {
        Ok(op.to_string())
    } else {
        Err(fail(format!(
            "`{op}` is not an operation name (e.g. board.get, artboard.inspect, agent.claim)"
        )))
    }
}

fn read_body(body: Option<&str>) -> CliResult<Value> {
    let text = match body.map(str::trim) {
        None | Some("") => return Ok(json!({})),
        Some("-") => {
            let mut text = String::new();
            std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
                .map_err(|e| fail(format!("cannot read the JSON body from stdin: {e}")))?;
            text
        }
        Some(arg) => match arg.strip_prefix('@') {
            Some(path) => std::fs::read_to_string(path)
                .map_err(|e| fail(format!("cannot read {path}: {e}")))?,
            None => arg.to_string(),
        },
    };
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    let value: Value = serde_json::from_str(&text)
        .map_err(|e| fail(format!("the body is not valid JSON: {e}")))?;
    if !value.is_object() {
        return Err(fail(
            "the body must be a JSON object, e.g. '{\"cardId\": \"1A\"}'",
        ));
    }
    Ok(value)
}

/// Long-polls wait their own `seconds` plus slack; PDF export gets extra time.
fn api_timeout(op: &str, body: &Value) -> Duration {
    match op {
        "mention.wait" | "events.wait" => {
            let seconds = body
                .get("seconds")
                .and_then(Value::as_u64)
                .unwrap_or(canvas_mcp::tools::DEFAULT_WAIT_SECONDS)
                .min(canvas_mcp::tools::MAX_WAIT_SECONDS);
            Duration::from_secs(seconds + 30)
        }
        "export.pdf" => Duration::from_secs(600),
        _ => Duration::from_secs(120),
    }
}

fn api_url(base: &str, op: &str, project: &str) -> CliResult<reqwest::Url> {
    let base = base.trim().trim_end_matches('/');
    let mut url = reqwest::Url::parse(&format!("{base}/api/{op}"))
        .map_err(|e| fail(format!("`{base}` is not a valid server URL: {e}")))?;
    url.query_pairs_mut().append_pair("project", project);
    Ok(url)
}

fn is_loopback_url(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") || host.to_ascii_lowercase().ends_with(".localhost") {
        return true;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    bare.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

/// What `op` takes, from the catalog the MCP bridge serves (`napkin api OP --fields`).
fn api_fields(op: &str) -> CliResult<String> {
    let ops = canvas_mcp::tools::TOOL_OPS;
    let Some((tool, _)) = ops.iter().find(|(_, known)| *known == op) else {
        let known: Vec<&str> = ops.iter().map(|(_, op)| *op).collect();
        return Err(fail(format!(
            "`{op}` is not an operation this build describes. Operations: {}",
            known.join(", ")
        )));
    };
    let tool = canvas_mcp::tool_definitions()
        .into_iter()
        .find(|def| def["name"] == *tool)
        .unwrap_or_default();
    let schema = &tool["inputSchema"];
    let required: Vec<&str> = schema["required"]
        .as_array()
        .map(|names| names.iter().filter_map(|name| name.as_str()).collect())
        .unwrap_or_default();
    let mut out = format!("{op}\n  {}\n", tool["description"].as_str().unwrap_or(""));
    // `project` and `agent` are the --project and --agent flags here, not body fields.
    let fields: Vec<(&String, &serde_json::Value)> = schema["properties"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(name, _)| !matches!(name.as_str(), "project" | "agent"))
        .collect();
    if fields.is_empty() {
        out.push_str("\nTakes no fields.\n");
        return Ok(out);
    }
    out.push_str("\nFields of the JSON body:\n");
    let width = fields.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
    for (name, field) in fields {
        let kind = match field["enum"].as_array() {
            Some(values) => values
                .iter()
                .filter_map(|value| value.as_str())
                .collect::<Vec<_>>()
                .join("|"),
            None => field["type"].as_str().unwrap_or("any").to_string(),
        };
        let must = if required.contains(&name.as_str()) {
            ", required"
        } else {
            ""
        };
        out.push_str(&format!(
            "  {name:<width$}  ({kind}{must}) {}\n",
            field["description"].as_str().unwrap_or("")
        ));
    }
    Ok(out)
}

fn run_api(args: ApiArgs) -> CliResult {
    init_tracing("warn", true);
    let op = normalize_op(&args.op)?;
    if args.fields {
        print!("{}", api_fields(&op)?);
        return Ok(());
    }
    let body = read_body(args.body.as_deref())?;
    let url = api_url(&args.url, &op, &args.project)?;
    let timeout = api_timeout(&op, &body);
    let token = normalize_optional(args.token.as_deref());
    let rt = runtime(false)?;
    let (status, text) = rt.block_on(async {
        let mut client_builder =
            reqwest::Client::builder().connect_timeout(Duration::from_secs(5));
        if is_loopback_url(&url) {
            client_builder = client_builder.no_proxy();
        }
        let client = client_builder
            .build()
            .map_err(|e| fail(format!("cannot build the HTTP client: {e}")))?;
        let mut request = client.post(url.clone()).timeout(timeout).json(&body);
        if let Some(agent) = &args.agent {
            request = request.header(canvas_server::AGENT_HEADER, agent.as_str());
        }
        if let Some(token) = &token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.map_err(|e| {
            if e.is_connect() {
                fail(format!(
                    "cannot reach the canvas server at {} — start it with `napkin serve` or `napkin open`, or pass --url / NAPKIN_URL",
                    args.url
                ))
            } else if e.is_timeout() {
                fail(format!("`{op}` timed out after {}s", timeout.as_secs()))
            } else {
                fail(format!("request to {url} failed: {e}"))
            }
        })?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| fail(format!("reading the response failed: {e}")))?;
        Ok::<_, Failure>((status, text))
    })?;

    let value = if text.trim().is_empty() {
        json!({ "ok": status.is_success() })
    } else {
        serde_json::from_str(&text).unwrap_or(Value::String(text))
    };
    print_json(&value);
    if status.is_success() {
        Ok(())
    } else {
        let message = value
            .get("error")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                status
                    .canonical_reason()
                    .unwrap_or("request failed")
                    .to_string()
            });
        Err(fail(format!("{op}: HTTP {}: {message}", status.as_u16())))
    }
}

// =================================================================================================
// bench
// =================================================================================================

/// Summary statistics over samples (same unit as the samples).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Stats {
    n: usize,
    mean: f64,
    p50: f64,
    p95: f64,
    p99: f64,
    min: f64,
    max: f64,
}

impl Stats {
    fn of(samples: &[f64]) -> Self {
        let mut sorted: Vec<f64> = samples.iter().copied().filter(|v| v.is_finite()).collect();
        sorted.sort_by(f64::total_cmp);
        let n = sorted.len();
        if n == 0 {
            return Self {
                n: 0,
                mean: 0.0,
                p50: 0.0,
                p95: 0.0,
                p99: 0.0,
                min: 0.0,
                max: 0.0,
            };
        }
        Self {
            n,
            mean: sorted.iter().sum::<f64>() / n as f64,
            p50: percentile(&sorted, 50.0),
            p95: percentile(&sorted, 95.0),
            p99: percentile(&sorted, 99.0),
            min: sorted[0],
            max: sorted[n - 1],
        }
    }

    /// `{"samples", "mean<unit>", "p50<unit>", ...}`.
    fn json(&self, unit: &str) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("samples".into(), json!(self.n));
        for (name, v) in [
            ("mean", self.mean),
            ("p50", self.p50),
            ("p95", self.p95),
            ("p99", self.p99),
            ("min", self.min),
            ("max", self.max),
        ] {
            map.insert(format!("{name}{unit}"), json!(round3(v)));
        }
        Value::Object(map)
    }
}

/// `fields` (a JSON object) with `stats` merged in at the same level, so the headline numbers
/// have the shortest keys (`hotReload.p50Ms`, not `hotReload.breakdown.patch.p50Ms`): tools such
/// as `scripts/bench_vs_chromium.py` pick metrics by key tokens and prefer the shortest match.
fn with_stats(mut fields: Value, stats: &Stats, unit: &str) -> Value {
    if let (Value::Object(map), Value::Object(extra)) = (&mut fields, stats.json(unit)) {
        map.extend(extra);
    }
    fields
}

/// Nearest-rank percentile of an ascending, non-empty slice.
fn percentile(sorted: &[f64], p: f64) -> f64 {
    let rank = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round() / 1000.0
}

fn human_bytes(bytes: u64) -> String {
    let b = bytes as f64;
    if b >= 1024.0 * 1024.0 {
        format!("{:.1} MB", b / (1024.0 * 1024.0))
    } else if b >= 1024.0 {
        format!("{:.0} KB", b / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Tiny deterministic generator so hit-test queries are reproducible run to run.
struct Lcg(u64);

impl Lcg {
    fn next_unit(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// Peak resident set size of this process in MiB.
fn peak_rss_mb() -> Option<f64> {
    #[cfg(all(unix, target_pointer_width = "64"))]
    {
        // `struct rusage` on 64-bit macOS and Linux: two 16-byte `timeval`s, then 14 longs.
        #[repr(C)]
        struct RUsage {
            utime: [i64; 2],
            stime: [i64; 2],
            longs: [std::ffi::c_long; 14],
        }
        unsafe extern "C" {
            fn getrusage(who: std::ffi::c_int, usage: *mut RUsage) -> std::ffi::c_int;
        }
        const RUSAGE_SELF: std::ffi::c_int = 0;
        let mut usage = RUsage {
            utime: [0; 2],
            stime: [0; 2],
            longs: [0; 14],
        };
        // SAFETY: `usage` is a writable, correctly sized and aligned `struct rusage`.
        if unsafe { getrusage(RUSAGE_SELF, &mut usage) } == 0 {
            let max_rss = usage.longs[0] as f64;
            // macOS reports bytes, Linux kibibytes.
            let bytes = if cfg!(target_os = "macos") {
                max_rss
            } else {
                max_rss * 1024.0
            };
            return Some(bytes / (1024.0 * 1024.0));
        }
    }
    // Fallback: current RSS from `ps` (KiB).
    let out = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    let kib: f64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    Some(kib / 1024.0)
}

/// One source slide of the benchmark deck, read once into memory.
struct SourceSlide {
    rel_path: String,
    dir: PathBuf,
    html: String,
    viewport: [u32; 2],
}

fn progress(json: bool, message: &str) {
    if !json {
        eprintln!("  · {message}");
    }
}

fn run_bench(args: BenchArgs) -> CliResult {
    init_tracing("warn", true);
    let slides = args.slides as usize;
    let deck = existing_dir(&args.deck).map_err(|Failure(m)| {
        fail(format!(
            "{m} (run from the napkin-canvas checkout or pass --deck <DIR>)"
        ))
    })?;
    let found = canvas_watch::discover_artboards(&deck)
        .map_err(|e| fail(format!("cannot scan {}: {e}", deck.display())))?;
    if found.is_empty() {
        return Err(fail(format!("no .html artboards in {}", deck.display())));
    }
    let sources = found
        .iter()
        .map(|board| {
            let html = std::fs::read_to_string(&board.path)
                .map_err(|e| fail(format!("cannot read {}: {e}", board.path.display())))?;
            Ok(SourceSlide {
                rel_path: board.rel_path.clone(),
                dir: board
                    .path
                    .parent()
                    .map_or_else(|| deck.clone(), Path::to_path_buf),
                html,
                viewport: board.viewport,
            })
        })
        .collect::<CliResult<Vec<_>>>()?;
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    if !args.json {
        println!(
            "napkin bench  {}  ({} source slides tiled to {slides}, {profile} build)",
            deck.display(),
            sources.len()
        );
        if cfg!(debug_assertions) {
            println!(
                "  note: debug build; run `cargo run --release -p canvas-cli -- bench` for real numbers"
            );
        }
    }
    let build = |source: &SourceSlide| -> CliResult<ArtboardDoc> {
        ArtboardDoc::from_html(source.html.clone(), Some(&source.dir), source.viewport, 1.0)
            .map_err(|e| fail(format!("cannot load {}: {e}", source.rel_path)))
    };

    // 1. Cold parse + style + layout per slide.
    progress(args.json, "cold load (parse + stylo + taffy + parley)");
    let mut docs = Vec::with_capacity(slides);
    let mut load_samples = Vec::with_capacity(slides);
    for i in 0..slides {
        let t = Instant::now();
        docs.push(build(&sources[i % sources.len()])?);
        load_samples.push(ms(t.elapsed()));
    }
    let first_load_ms = load_samples[0];
    // The first load pays one-time font database and style-system setup; report it apart.
    let load = Stats::of(if slides > 1 {
        &load_samples[1..]
    } else {
        &load_samples[..]
    });

    // 2. SkPicture display-list recording per slide.
    progress(args.json, "SkPicture display lists");
    let t = Instant::now();
    canvas_render::record_artboard_picture(&mut docs[0])
        .map_err(|e| fail(format!("recording failed: {e}")))?;
    let record_warmup_ms = ms(t.elapsed());
    let mut record_samples = Vec::with_capacity(slides);
    for doc in &mut docs {
        let t = Instant::now();
        canvas_render::record_artboard_picture(doc)
            .map_err(|e| fail(format!("recording failed: {e}")))?;
        record_samples.push(ms(t.elapsed()));
    }
    let record = Stats::of(&record_samples);

    // 3. Hot reload: surgical text edit -> re-parse + re-layout -> re-record.
    progress(args.json, "hot reload (patch + relayout + record)");
    let hot = bench_hot_reload(&sources[0], &build)?;

    // 4. Pan/zoom frame time on Metal GPU (or Skia CPU raster fallback).
    progress(
        args.json,
        &format!("pan/zoom 1440x900 x{} frames", args.frames),
    );
    let pan_zoom_bench =
        canvas_render::bench_pan_zoom_frames(&mut docs, [1440, 900], args.frames as usize)
            .map_err(|e| fail(format!("pan/zoom benchmark failed: {e}")))?;
    let pan_zoom_stats = Stats::of(&pan_zoom_bench.samples_ms);
    let pan_zoom_fps = if pan_zoom_stats.mean > 0.0 {
        1000.0 / pan_zoom_stats.mean
    } else {
        0.0
    };

    // 5. Hit-testing.
    progress(args.json, "hit-test (1000 queries)");
    let hit_doc = &docs[1.min(docs.len() - 1)];
    let [vw, vh] = hit_doc.viewport;
    let mut rng = Lcg(0x5eed_cafe_f00d);
    for _ in 0..20 {
        hit_test(hit_doc, f64::from(vw) / 2.0, f64::from(vh) / 2.0);
    }
    let mut hit_samples = Vec::with_capacity(1000);
    let mut hits = 0usize;
    for _ in 0..1000 {
        let (x, y) = (
            rng.next_unit() * f64::from(vw),
            rng.next_unit() * f64::from(vh),
        );
        let t = Instant::now();
        let found = hit_test(hit_doc, x, y);
        hit_samples.push(t.elapsed().as_secs_f64() * 1e6);
        hits += usize::from(found.is_some());
    }
    let hit = Stats::of(&hit_samples);

    // 6. Headless PNG screenshots.
    progress(args.json, "PNG screenshots @1x and @0.5x");
    let shots = slides.clamp(4, 12);
    let mut png = Vec::new();
    for scale in [1.0f32, 0.5] {
        canvas_render::render_artboard_png(&mut docs[0], scale, None)
            .map_err(|e| fail(format!("screenshot failed: {e}")))?;
        let mut samples = Vec::with_capacity(shots);
        let mut bytes = 0usize;
        let mut size = (0, 0);
        for i in 0..shots {
            let doc = &mut docs[i % slides];
            let t = Instant::now();
            let shot = canvas_render::render_artboard_png(doc, scale, None)
                .map_err(|e| fail(format!("screenshot failed: {e}")))?;
            samples.push(ms(t.elapsed()));
            bytes += shot.png.len();
            size = (shot.width, shot.height);
        }
        png.push((scale, size, Stats::of(&samples), bytes / shots.max(1)));
    }

    // 7. Vector-text PDF of the whole deck.
    progress(args.json, "vector PDF export");
    let t = Instant::now();
    let pdf_bytes = {
        let mut refs: Vec<&mut ArtboardDoc> = docs.iter_mut().collect();
        canvas_render::export_deck_pdf_bytes(&mut refs)
            .map_err(|e| fail(format!("PDF export failed: {e}")))?
    };
    let pdf_ms = ms(t.elapsed());

    // 8. Memory.
    let rss = peak_rss_mb();

    if args.json {
        // Objects keyed `scale1x` / `scale05x` (not an array) so every number is addressable.
        let png_json: serde_json::Map<String, Value> = png
            .iter()
            .map(|(scale, (w, h), stats, avg)| {
                let key = if *scale == 1.0 { "scale1x" } else { "scale05x" };
                let fields = json!({
                    "scale": scale,
                    "width": w,
                    "height": h,
                    "avgBytes": avg,
                });
                (key.to_string(), with_stats(fields, stats, "Ms"))
            })
            .collect();
        print_json(&json!({
            "deck": display(&deck),
            "profile": profile,
            "sourceSlides": sources.len(),
            "slides": slides,
            "viewport": sources[0].viewport,
            "coldLoad": with_stats(json!({ "firstMs": round3(first_load_ms) }), &load, "Ms"),
            "pictureRecord": with_stats(
                json!({ "warmupMs": round3(record_warmup_ms) }),
                &record,
                "Ms",
            ),
            "hotReload": hot.json(),
            "panZoom": with_stats(
                json!({
                    "available": true,
                    "backend": pan_zoom_bench.backend,
                    "frames": pan_zoom_bench.frames,
                    "warmupFrames": pan_zoom_bench.warmup_frames,
                    "viewport": pan_zoom_bench.viewport,
                    "fps": round2(pan_zoom_fps),
                }),
                &pan_zoom_stats,
                "Ms",
            ),
            "hitTest": {
                "queries": hit_samples.len(),
                "hits": hits,
                "meanUs": round3(hit.mean),
                "distribution": hit.json("Us"),
            },
            "png": png_json,
            "pdf": {
                "pages": slides,
                "totalMs": round3(pdf_ms),
                "msPerPage": round3(pdf_ms / slides as f64),
                "bytes": pdf_bytes.len(),
            },
            "peakRssMb": rss.map(round2),
        }));
        return Ok(());
    }

    let row = |label: &str, value: String| println!("  {label:<38} {value}");
    let triple = |s: &Stats, unit: &str| {
        format!(
            "mean {:>8.3} {unit}  p50 {:>8.3}  p95 {:>8.3}",
            s.mean, s.p50, s.p95
        )
    };
    println!();
    row("1 cold load / slide", triple(&load, "ms"));
    row(
        "  first slide (fonts + stylo init)",
        format!("{first_load_ms:.1} ms"),
    );
    row("2 SkPicture record / slide", triple(&record, "ms"));
    row(
        "  first record (font manager init)",
        format!("{record_warmup_ms:.1} ms"),
    );
    row(
        "3 hot reload (edit -> new picture)",
        triple(&hot.total, "ms"),
    );
    // Last selector step only (`div.brand-mark`, not the whole ancestor chain).
    let edited = hot.selector.rsplit('>').next().unwrap_or("").trim();
    row(
        &format!("  edits {edited}"),
        format!(
            "patch {:.3} · relayout {:.2} · record {:.2} ms",
            hot.patch.mean, hot.relayout.mean, hot.record.mean
        ),
    );
    if let Some(in_place) = &hot.in_place {
        row("  in-place text (no re-parse)", triple(in_place, "ms"));
    }
    row(
        &format!(
            "4 pan/zoom 1440x900 x{} ({})",
            pan_zoom_bench.frames, pan_zoom_bench.backend
        ),
        format!("{}  ({pan_zoom_fps:.0} fps)", triple(&pan_zoom_stats, "ms")),
    );
    row(
        &format!("5 hit-test ({} queries)", hit_samples.len()),
        triple(&hit, "µs"),
    );
    for (scale, (w, h), stats, avg) in &png {
        row(
            &format!("6 PNG {w}x{h} @{scale}x"),
            format!("{}  ~{}", triple(stats, "ms"), human_bytes(*avg as u64)),
        );
    }
    row(
        &format!("7 PDF {slides} pages"),
        format!(
            "{pdf_ms:.1} ms total · {:.2} ms/page · {}",
            pdf_ms / slides as f64,
            human_bytes(pdf_bytes.len() as u64)
        ),
    );
    row(
        "8 peak RSS",
        rss.map_or_else(|| "unavailable".to_string(), |mb| format!("{mb:.1} MB")),
    );
    Ok(())
}

/// Hot-reload latency samples.
struct HotReload {
    selector: String,
    patch: Stats,
    relayout: Stats,
    record: Stats,
    total: Stats,
    in_place: Option<Stats>,
}

impl HotReload {
    /// Total edit-to-picture latency at the top level, per-stage numbers under `breakdown`.
    fn json(&self) -> Value {
        with_stats(
            json!({
                "selector": self.selector,
                "breakdown": {
                    "patch": self.patch.json("Ms"),
                    "relayout": self.relayout.json("Ms"),
                    "record": self.record.json("Ms"),
                },
                "inPlaceText": self.in_place.as_ref().map(|s| s.json("Ms")),
            }),
            &self.total,
            "Ms",
        )
    }
}

/// Repeatedly rewrites one text element in memory, then re-parses, re-lays out and re-records
/// the artboard: the engine work behind a file save showing up on the canvas (the watcher's
/// debounce and disk I/O are not included).
fn bench_hot_reload(
    source: &SourceSlide,
    build: &dyn Fn(&SourceSlide) -> CliResult<ArtboardDoc>,
) -> CliResult<HotReload> {
    const WARMUP: usize = 3;
    const ITERATIONS: usize = 40;
    let mut doc = build(source)?;
    let target = inspect_elements(&doc)
        .into_iter()
        .find(|el| {
            el.editable_text
                && el.text_span.is_some()
                && el.text.as_deref().is_some_and(|t| !t.trim().is_empty())
        })
        .ok_or_else(|| fail(format!("{} has no editable text to patch", source.rel_path)))?;
    let original = target.text.clone().unwrap_or_default();
    let mut samples = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let mut in_place_samples = Vec::new();
    let mut in_place_doc = build(source)?;
    for i in 0..WARMUP + ITERATIONS {
        let next_text = format!("{original} {i}");
        let patch = StylePatch {
            selector: Some(target.selector.clone()),
            text: Some(next_text.clone()),
            ..StylePatch::default()
        };
        let t0 = Instant::now();
        let result = apply_patch(&source.html, &patch)
            .map_err(|e| fail(format!("patching {} failed: {e}", target.selector)))?;
        let t1 = Instant::now();
        doc.reload_html(result.html.clone())
            .map_err(|e| fail(format!("reloading {} failed: {e}", source.rel_path)))?;
        let t2 = Instant::now();
        canvas_render::record_artboard_picture(&mut doc)
            .map_err(|e| fail(format!("recording failed: {e}")))?;
        let t3 = Instant::now();
        if i >= WARMUP {
            samples[0].push(ms(t1 - t0));
            samples[1].push(ms(t2 - t1));
            samples[2].push(ms(t3 - t2));
            samples[3].push(ms(t3 - t0));
        }

        let ti0 = Instant::now();
        let ok = in_place_doc
            .update_text_in_place(&target.selector, &next_text, result.html, None, false)
            .is_ok();
        if ok {
            canvas_render::record_artboard_picture(&mut in_place_doc)
                .map_err(|e| fail(format!("recording failed: {e}")))?;
            if i >= WARMUP {
                in_place_samples.push(ms(ti0.elapsed()));
            }
        }
    }
    Ok(HotReload {
        selector: target.selector,
        patch: Stats::of(&samples[0]),
        relayout: Stats::of(&samples[1]),
        record: Stats::of(&samples[2]),
        total: Stats::of(&samples[3]),
        in_place: (!in_place_samples.is_empty()).then(|| Stats::of(&in_place_samples)),
    })
}

// =================================================================================================
// Tests
// =================================================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Command {
        let mut argv = vec!["napkin"];
        argv.extend_from_slice(args);
        Cli::try_parse_from(argv)
            .unwrap_or_else(|e| panic!("{args:?} failed to parse: {e}"))
            .command
    }

    fn parse_err(args: &[&str]) -> clap::error::ErrorKind {
        let mut argv = vec!["napkin"];
        argv.extend_from_slice(args);
        Cli::try_parse_from(argv)
            .expect_err(&format!("{args:?} should not parse"))
            .kind()
    }

    fn env_unset(name: &str) -> bool {
        std::env::var_os(name).is_none()
    }

    #[test]
    fn command_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn no_arguments_prints_help() {
        assert_eq!(
            parse_err(&[]),
            clap::error::ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand
        );
    }

    #[test]
    fn the_app_starts_on_the_home_screen_and_a_bare_command_prints_help() {
        let bundled = Path::new("/Applications/Napkin Canvas.app/Contents/MacOS/napkin");
        let plain = Path::new("/usr/local/bin/napkin");
        assert!(in_app_bundle(bundled) && !in_app_bundle(plain));
        assert!(!in_app_bundle(Path::new("/src/MacOS/napkin")));
        assert!(!in_app_bundle(Path::new("napkin")));

        let args = |list: &[&str]| list.iter().map(Into::into).collect::<Vec<_>>();
        assert_eq!(
            command_line(args(&["napkin"]), Some(bundled)),
            args(&["napkin", "open"])
        );
        assert_eq!(
            command_line(args(&["napkin"]), Some(plain)),
            args(&["napkin"])
        );
        // The same program run by an agent or a terminal does what it is told.
        let mcp = args(&["napkin", "mcp", "--agent", "Claude"]);
        assert_eq!(command_line(mcp.clone(), Some(bundled)), mcp);
    }

    /// The value after `key` in the app's property list.
    fn plist_string<'a>(plist: &'a str, key: &str) -> Option<&'a str> {
        let (_, rest) = plist.split_once(&format!("<key>{key}</key>"))?;
        let (value, _) = rest.split_once("</string>")?;
        Some(value.trim_start().strip_prefix("<string>")?)
    }

    #[test]
    fn the_app_s_property_list_matches_the_program_and_the_script() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
        let plist = read("packaging/macos/Info.plist");
        let script = read("scripts/build-app.sh");
        let value = |key: &str| plist_string(&plist, key).unwrap_or_else(|| panic!("no {key}"));

        // The program recognises that it runs inside this bundle, under this name.
        let name = value("CFBundleName");
        let program = value("CFBundleExecutable");
        assert!(script.contains(&format!("name=\"{name}\"")));
        assert!(script.contains(&format!("$app/Contents/MacOS/{program}")));
        let exe = format!("/Applications/{name}.app/Contents/MacOS/{program}");
        assert!(in_app_bundle(Path::new(&exe)));

        let icon = value("CFBundleIconFile");
        assert!(script.contains(&format!("Contents/Resources/{icon}.icns")));
        let id = value("CFBundleIdentifier");
        assert!(id.split('.').count() >= 3);
        assert!(
            id.chars()
                .all(|c| c.is_ascii_alphanumeric() || ".-".contains(c))
        );
        for key in ["CFBundleVersion", "CFBundleShortVersionString"] {
            assert_eq!(value(key), "@VERSION@", "the script fills it in");
        }
        assert!(plist.contains("<string>public.folder</string>"));
    }

    fn listed(folder: &str, opens: u32) -> BoardRecord {
        BoardRecord {
            folder: PathBuf::from(folder),
            data_dir: PathBuf::from(folder).join(".canvas-data"),
            project: "default".into(),
            opened_ms: 1_000_000,
            opens,
        }
    }

    #[test]
    fn boards_flags() {
        let Command::Boards(args) = parse(&["boards"]) else {
            panic!("expected boards");
        };
        assert_eq!(
            (args.scan, args.forget, args.prune, args.json),
            (None, None, false, false)
        );

        // `--scan` alone means the home folder; with a value, that folder.
        let Command::Boards(args) = parse(&["boards", "--scan", "--json"]) else {
            panic!("expected boards");
        };
        assert_eq!((args.scan, args.json), (Some(PathBuf::from("~")), true));
        let Command::Boards(args) = parse(&["boards", "--scan", "work", "--prune"]) else {
            panic!("expected boards");
        };
        assert_eq!((args.scan, args.prune), (Some(PathBuf::from("work")), true));
    }

    #[test]
    fn a_board_is_opened_by_name_only_when_one_board_has_it() {
        let here = std::env::current_dir().unwrap();
        let folder = here.to_str().unwrap();
        let name = here.file_name().unwrap().to_str().unwrap().to_uppercase();
        let known = [listed(folder, 1), listed("/nowhere/deck", 1)];

        let found = board_named(&known, Path::new(&name)).unwrap();
        assert_eq!(found.map(|b| b.folder), Some(here.clone()));
        // A board whose folder is gone, a name nobody has and a path are not names.
        for other in ["deck", "no-such-board", "some/deck", "../deck", "/deck"] {
            assert_eq!(
                board_named(&known, Path::new(other)).unwrap(),
                None,
                "{other}"
            );
        }

        // Two boards with one name: neither is guessed.
        let parent = here.parent().unwrap();
        let twin = [
            listed(parent.to_str().unwrap(), 1),
            listed(parent.to_str().unwrap(), 1),
        ];
        let twin_name = parent.file_name().unwrap();
        let Failure(message) = board_named(&twin, Path::new(twin_name)).unwrap_err();
        assert!(message.starts_with("2 boards are called"), "{message}");
        assert_eq!(message.matches("napkin open").count(), 2);
    }

    #[test]
    fn the_list_of_boards_says_where_each_one_is() {
        let now = 1_000_000 + 2 * 3_600_000;
        let here = std::env::current_dir().unwrap();
        let mut open = boards::summarize(listed(here.to_str().unwrap(), 4));
        (open.artboards, open.cards) = (12, 15);
        open.projects = vec!["default".into(), "demo".into()];
        let mut gone = boards::summarize(listed("/nowhere/old-pitch", 0));
        gone.record.data_dir = PathBuf::from("/elsewhere/data");

        let report = boards_report(
            &[open.clone(), gone],
            Path::new("/home/.napkin/boards.json"),
            now,
        );
        let lines: Vec<&str> = report.lines().collect();
        assert_eq!(lines[0], "2 boards, most recently opened first");
        let name = here.file_name().unwrap().to_str().unwrap();
        let width = name.len().max("old-pitch".len());
        assert_eq!(
            lines[2],
            format!("  {name:<width$}   12 artboards · opened 2 hours ago")
        );
        assert_eq!(lines[3], format!("  {}", boards::display_path(&here)));
        assert_eq!(lines[4], "  projects: default, demo");
        assert_eq!(
            lines[6],
            format!("  {:<width$}   folder is gone", "old-pitch")
        );
        assert_eq!(lines[7], "  /nowhere/old-pitch");
        assert_eq!(lines[8], "  data in /elsewhere/data");
        assert!(report.contains("napkin boards --prune"));
        assert!(report.ends_with("This list:  /home/.napkin/boards.json\n"));

        let alone = boards_report(&[open], Path::new("/b.json"), now);
        assert!(alone.starts_with("1 board, most recently opened first"));
        assert!(!alone.contains("--prune"));

        let empty = boards_report(&[], Path::new("/b.json"), now);
        assert!(empty.starts_with("No boards yet."));
        assert!(empty.contains("napkin boards --scan"));
    }

    #[test]
    fn open_defaults_and_flags() {
        let Command::Open(args) = parse(&["open"]) else {
            panic!("expected open");
        };
        assert_eq!(args.dir, None, "no folder means the home screen");
        assert_eq!(args.project, "default");
        assert_eq!(args.host, "127.0.0.1");
        assert_eq!(args.port, 4318);
        assert_eq!(args.data_dir, None);
        assert_eq!(args.theme(), None);

        let Command::Open(args) = parse(&[
            "open",
            "examples/demo-deck",
            "--project",
            "demo",
            "--host",
            "0.0.0.0",
            "--port",
            "5000",
            "--data-dir",
            "/tmp/data",
            "--light",
        ]) else {
            panic!("expected open");
        };
        assert_eq!(args.dir, Some(PathBuf::from("examples/demo-deck")));
        assert_eq!(args.project, "demo");
        assert_eq!(args.host, "0.0.0.0");
        assert_eq!(args.port, 5000);
        assert_eq!(args.data_dir, Some(PathBuf::from("/tmp/data")));
        assert_eq!(args.theme(), Some(ThemeMode::Light));

        let Command::Open(args) = parse(&["open", "--dark"]) else {
            panic!("expected open");
        };
        assert_eq!(args.theme(), Some(ThemeMode::Dark));

        let Command::Open(args) = parse(&["open", "."]) else {
            panic!("expected open");
        };
        assert_eq!(args.dir, Some(PathBuf::from(".")));
        // The home screen has no project or data folder of its own.
        for flag in ["--project", "--data-dir"] {
            assert_eq!(
                parse_err(&["open", flag, "x"]),
                clap::error::ErrorKind::MissingRequiredArgument
            );
        }

        assert_eq!(
            parse_err(&["open", "--light", "--dark"]),
            clap::error::ErrorKind::ArgumentConflict
        );
        assert_eq!(
            parse_err(&["open", "--project", "bad name"]),
            clap::error::ErrorKind::ValueValidation
        );
    }

    #[test]
    fn serve_defaults_and_flags() {
        let Command::Serve(args) = parse(&["serve"]) else {
            panic!("expected serve");
        };
        assert_eq!(args.dir, None);
        if env_unset("NAPKIN_HOST") {
            assert_eq!(args.host, "127.0.0.1");
        }
        if env_unset("NAPKIN_PORT") {
            assert_eq!(args.port, 4318);
        }
        if env_unset("NAPKIN_PROJECT") {
            assert_eq!(args.project, "default");
        }
        if env_unset("NAPKIN_TOKEN") {
            assert_eq!(args.token, None);
        }
        if env_unset("NAPKIN_ALLOW_INSECURE_NO_AUTH") {
            assert!(!args.allow_insecure_no_auth);
        }
        if env_unset("NAPKIN_ALLOWED_ORIGINS") {
            assert!(args.allowed_origins.is_empty());
        }
        if env_unset("NAPKIN_PUBLIC_URL") {
            assert_eq!(args.public_url, None);
        }
        let config = server_config(&args).unwrap();
        assert_eq!(config.workspace_dir, None);
        if env_unset("NAPKIN_DATA_DIR") {
            assert_eq!(config.data_dir, PathBuf::from(".canvas-data"));
        }

        let deck = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck");
        let deck_arg = deck.to_string_lossy().into_owned();
        let Command::Serve(args) = parse(&[
            "serve",
            deck_arg.as_str(),
            "--port",
            "0",
            "--project",
            "demo",
        ]) else {
            panic!("expected serve");
        };
        assert_eq!(args.port, 0);
        let config = server_config(&args).unwrap();
        let canonical = std::fs::canonicalize(&deck).unwrap();
        assert_eq!(config.workspace_dir.as_deref(), Some(canonical.as_path()));
        if env_unset("NAPKIN_DATA_DIR") {
            assert_eq!(config.data_dir, canonical.join(".canvas-data"));
        }
        assert_eq!(config.default_project, "demo");

        let Command::Serve(args) = parse(&["serve", "--data-dir", "/tmp/canvas"]) else {
            panic!("expected serve");
        };
        assert_eq!(
            server_config(&args).unwrap().data_dir,
            PathBuf::from("/tmp/canvas")
        );
        assert!(
            server_config(&ServeArgs {
                dir: Some(PathBuf::from("/definitely/not/here")),
                host: "127.0.0.1".into(),
                port: 0,
                project: "default".into(),
                data_dir: None,
                token: None,
                allow_insecure_no_auth: false,
                allowed_origins: Vec::new(),
                public_url: None,
            })
            .is_err()
        );
    }

    #[test]
    fn serve_cloud_flags_and_config() {
        let Command::Serve(args) = parse(&[
            "serve",
            "--host",
            "0.0.0.0",
            "--port",
            "8080",
            "--token",
            "secret-tok-42",
            "--allow-insecure-no-auth",
            "--allowed-origin",
            "https://a.example.com,https://b.example.com",
            "--allowed-origin",
            "https://c.example.com",
            "--public-url",
            "https://canvas.example.com/",
        ]) else {
            panic!("expected serve");
        };
        assert_eq!(args.host, "0.0.0.0");
        assert_eq!(args.port, 8080);
        assert_eq!(args.token.as_deref(), Some("secret-tok-42"));
        assert!(args.allow_insecure_no_auth);
        assert_eq!(
            args.allowed_origins,
            vec![
                "https://a.example.com",
                "https://b.example.com",
                "https://c.example.com",
            ]
        );
        assert_eq!(
            args.public_url.as_deref(),
            Some("https://canvas.example.com/")
        );

        let config = server_config(&args).unwrap();
        assert_eq!(config.token.as_deref(), Some("secret-tok-42"));
        assert!(config.allow_insecure_no_auth);
        assert_eq!(
            config.allowed_origins,
            vec![
                "https://a.example.com",
                "https://b.example.com",
                "https://c.example.com",
            ]
        );
        assert_eq!(
            config.public_url.as_deref(),
            Some("https://canvas.example.com")
        );
    }

    #[test]
    fn serve_banner_explains_how_to_connect() {
        let config = canvas_server::ServerConfig::for_workspace("/work/deck");
        let banner = serve_banner(DEFAULT_URL, &config, Some(4));
        assert!(banner.contains("canvas server  http://127.0.0.1:4318"));
        assert!(banner.contains("web ui       http://127.0.0.1:4318"));
        assert!(banner.contains("local loopback mode"));
        assert!(banner.contains("(4 artboards)"));
        assert!(banner.contains("claude mcp add napkin -- napkin mcp --agent Claude"));
        assert!(banner.contains("codex mcp add napkin -- napkin mcp --agent Codex"));
        let custom = serve_banner("http://127.0.0.1:5000", &config, Some(1));
        assert!(custom.contains("napkin mcp --url http://127.0.0.1:5000 --agent Claude"));
        assert!(custom.contains("(1 artboard)"));
    }

    #[test]
    fn serve_banner_remote_auth_never_prints_token() {
        let mut config = canvas_server::ServerConfig::for_workspace("/work/deck");
        config.host = "0.0.0.0".into();
        config.token = Some("super-secret-token-value".into());
        config.public_url = Some("https://canvas.example.com/".into());

        let banner = serve_banner("http://0.0.0.0:4318", &config, Some(2));
        assert!(banner.contains("web ui       https://canvas.example.com"));
        assert!(banner.contains("bearer token enabled"));
        assert!(
            banner
                .contains("NAPKIN_URL=https://canvas.example.com NAPKIN_TOKEN=<TOKEN> napkin mcp")
        );
        assert!(
            !banner.contains("super-secret-token-value"),
            "banner must never print the actual token: {banner}"
        );
    }

    #[test]
    fn mcp_flags() {
        let Command::Mcp(args) = parse(&["mcp"]) else {
            panic!("expected mcp");
        };
        if env_unset("NAPKIN_URL") {
            assert_eq!(args.url, DEFAULT_URL);
        }
        if env_unset("NAPKIN_AGENT") {
            assert_eq!(args.agent, None);
        }
        if env_unset("NAPKIN_TOKEN") {
            assert_eq!(args.token, None);
        }
        let Command::Mcp(args) = parse(&[
            "mcp",
            "--url",
            "http://127.0.0.1:9000",
            "--agent",
            "Codex-2",
            "--token",
            "mcp-secret",
        ]) else {
            panic!("expected mcp");
        };
        assert_eq!(args.url, "http://127.0.0.1:9000");
        assert_eq!(args.agent.as_deref(), Some("Codex-2"));
        assert_eq!(args.token.as_deref(), Some("mcp-secret"));
        assert_eq!(
            parse_err(&["mcp", "--agent", "Claude Code"]),
            clap::error::ErrorKind::ValueValidation
        );
    }

    #[test]
    fn shot_defaults_and_flags() {
        let Command::Shot(args) = parse(&["shot", "deck/01-cover.html"]) else {
            panic!("expected shot");
        };
        assert_eq!(args.file, PathBuf::from("deck/01-cover.html"));
        assert_eq!(args.out, None);
        assert_eq!((args.width, args.height, args.scale), (None, None, 1.0));
        assert_eq!(args.selector, None);
        assert!(!args.json);
        assert_eq!(default_png_path(&args.file), PathBuf::from("01-cover.png"));

        let Command::Shot(args) = parse(&[
            "shot",
            "a.html",
            "-o",
            "/tmp/a.png",
            "--width",
            "1080",
            "--height",
            "1350",
            "--scale",
            "2",
            "--selector",
            ".hero-title",
            "--json",
        ]) else {
            panic!("expected shot");
        };
        assert_eq!(args.out, Some(PathBuf::from("/tmp/a.png")));
        assert_eq!(
            (args.width, args.height, args.scale),
            (Some(1080), Some(1350), 2.0)
        );
        assert_eq!(args.selector.as_deref(), Some(".hero-title"));
        assert!(args.json);

        for bad in [
            &["shot", "a.html", "--scale", "8"][..],
            &["shot", "a.html", "--scale", "nan"],
            &["shot", "a.html", "--width", "0"],
        ] {
            assert_eq!(
                parse_err(bad),
                clap::error::ErrorKind::ValueValidation,
                "{bad:?}"
            );
        }
        assert_eq!(
            parse_err(&["shot"]),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn pdf_flags() {
        let Command::Pdf(args) =
            parse(&["pdf", "examples/demo-deck", "extra.html", "-o", "deck.pdf"])
        else {
            panic!("expected pdf");
        };
        assert_eq!(
            args.inputs,
            [
                PathBuf::from("examples/demo-deck"),
                PathBuf::from("extra.html")
            ]
        );
        assert_eq!(args.out, PathBuf::from("deck.pdf"));
        assert_eq!((args.width, args.height), (None, None));
        assert!(!args.json);

        let Command::Pdf(args) = parse(&[
            "pdf", "a.html", "--out", "x.pdf", "--width", "1280", "--height", "720", "--json",
        ]) else {
            panic!("expected pdf");
        };
        assert_eq!((args.width, args.height), (Some(1280), Some(720)));
        assert!(args.json);

        assert_eq!(
            parse_err(&["pdf", "a.html"]),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            parse_err(&["pdf", "-o", "x.pdf"]),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn pdf_pages_expand_folders_in_natural_order() {
        let deck = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/demo-deck");
        let pages = collect_pdf_pages(std::slice::from_ref(&deck), None, None).unwrap();
        let names: Vec<String> = pages.iter().map(|p| file_name(&p.path)).collect();
        assert_eq!(
            names,
            [
                "01-cover.html",
                "02-overview.html",
                "03-agents.html",
                "04-features.html"
            ]
        );
        assert!(pages.iter().all(|p| p.viewport == [1920, 1080]));

        let cover = deck.join("01-cover.html");
        let mixed = collect_pdf_pages(&[cover, deck.clone()], Some(1280), None).unwrap();
        assert_eq!(mixed.len(), 5);
        assert!(mixed.iter().all(|p| p.viewport == [1280, 1080]));
        assert!(collect_pdf_pages(&[deck.join("missing.html")], None, None).is_err());
    }

    #[test]
    fn inspect_flags() {
        let Command::Inspect(args) = parse(&["inspect", "a.html"]) else {
            panic!("expected inspect");
        };
        assert_eq!((args.width, args.height, args.limit), (None, None, 100));
        assert_eq!((args.selector, args.x, args.y), (None, None, None));
        assert!(!args.tree);
        assert_eq!(args.max_depth, None);

        let Command::Inspect(args) = parse(&[
            "inspect",
            "a.html",
            "--selector",
            ".step-card",
            "--x",
            "-4.5",
            "--y",
            "300",
            "--width",
            "1280",
            "--height",
            "720",
            "--limit",
            "5",
        ]) else {
            panic!("expected inspect");
        };
        assert_eq!(args.selector.as_deref(), Some(".step-card"));
        assert_eq!(args.x.zip(args.y), Some((-4.5, 300.0)));
        assert_eq!(
            (args.width, args.height, args.limit),
            (Some(1280), Some(720), 5)
        );
        assert!(!args.tree);

        let Command::Inspect(args) = parse(&["inspect", "a.html", "--tree"]) else {
            panic!("expected inspect");
        };
        assert!(args.tree);
        assert_eq!(args.max_depth, None);

        let Command::Inspect(args) = parse(&["inspect", "a.html", "--tree", "--max-depth", "3"])
        else {
            panic!("expected inspect");
        };
        assert!(args.tree);
        assert_eq!(args.max_depth, Some(3));

        assert_eq!(
            parse_err(&["inspect", "a.html", "--x", "10"]),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            parse_err(&["inspect", "a.html", "--max-depth", "2"]),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        assert_eq!(
            parse_err(&["inspect", "a.html", "--tree", "--selector", "h1"]),
            clap::error::ErrorKind::ArgumentConflict
        );
        assert_eq!(
            parse_err(&["inspect", "a.html", "--tree", "--x", "10", "--y", "20"]),
            clap::error::ErrorKind::ArgumentConflict
        );
    }

    #[test]
    fn inspect_output_includes_overflows_and_net_failures() {
        let tmp = TempDir::new("inspect");
        let file = tmp.0.join("diag.html");
        let html = r#"<!doctype html>
<html>
<head>
  <title>Diag</title>
  <link rel="stylesheet" href="./missing.css">
  <style>
    body { margin: 0; width: 800px; height: 600px; }
    .spill {
      position: absolute;
      left: 720px;
      top: 520px;
      width: 200px;
      height: 120px;
      background: #2563eb;
    }
  </style>
</head>
<body>
  <div class="spill">Overflowing card</div>
  <img src="https://example.com/blocked.png" alt="remote">
</body>
</html>
"#;
        std::fs::write(&file, html).unwrap();
        let doc = load_doc(&file, [800, 600]).unwrap();
        let out = inspect_output(&doc, &file, None, None, 100);

        assert_eq!(out["title"], json!("Diag"));
        assert_eq!(out["viewport"], json!([800, 600]));

        let overflows = out["overflows"].as_array().expect("overflows array");
        assert_eq!(overflows.len(), 1, "{overflows:#?}");
        assert_eq!(overflows[0]["kind"], json!("viewport"));
        assert_eq!(overflows[0]["tag"], json!("div"));
        assert_eq!(overflows[0]["edges"], json!(["right", "bottom"]));

        let net_failures = out["netFailures"].as_array().expect("netFailures array");
        assert!(
            net_failures.iter().any(|f| {
                f["url"].as_str().is_some_and(|u| u.contains("missing.css"))
                    || f["reason"]
                        .as_str()
                        .is_some_and(|r| r.contains("missing.css"))
            }),
            "expected missing.css in netFailures: {net_failures:#?}"
        );
        assert!(
            net_failures.iter().any(|f| {
                f["url"]
                    .as_str()
                    .is_some_and(|u| u.contains("https://example.com/blocked.png"))
            }),
            "expected blocked remote url in netFailures: {net_failures:#?}"
        );

        // Tree mode runs cleanly on the same file.
        let file_arg = file.to_string_lossy().into_owned();
        let Command::Inspect(args) = parse(&[
            "inspect",
            file_arg.as_str(),
            "--tree",
            "--max-depth",
            "2",
            "--width",
            "800",
            "--height",
            "600",
        ]) else {
            panic!("expected inspect");
        };
        run_inspect(args).unwrap();
        let tree = artboard_tree(&doc, Some(1));
        assert!(tree.contains("div.spill"), "{tree}");
        assert!(tree.contains("[OVERFLOW right,bottom]"), "{tree}");

        // Clean artboard reports empty diagnostic arrays.
        let clean_file = tmp.0.join("clean.html");
        std::fs::write(
            &clean_file,
            "<!doctype html><html><body style=\"margin:0\"><p>OK</p></body></html>",
        )
        .unwrap();
        let clean_doc = load_doc(&clean_file, [800, 600]).unwrap();
        let clean_out = inspect_output(&clean_doc, &clean_file, None, None, 100);
        assert_eq!(clean_out["overflows"], json!([]));
        assert_eq!(clean_out["netFailures"], json!([]));
    }

    #[test]
    fn patch_flags() {
        let Command::Patch(args) = parse(&[
            "patch",
            "a.html",
            "--selector",
            ".hero-title",
            "--text",
            "-20% на всё",
            "--style",
            "color=#ff5a1f",
            "--style",
            "font-size = 72px",
            "--style",
            "opacity=",
            "--style",
            "outline=null",
            "--nudge",
            "-10,4.5",
            "--resize",
            "640,",
            "--hide",
            "--dry-run",
            "--json",
        ]) else {
            panic!("expected patch");
        };
        assert_eq!(args.selector, ".hero-title");
        assert_eq!(args.text.as_deref(), Some("-20% на всё"));
        assert_eq!(
            args.styles,
            [
                ("color".to_string(), Some("#ff5a1f".to_string())),
                ("font-size".to_string(), Some("72px".to_string())),
                ("opacity".to_string(), None),
                ("outline".to_string(), None),
            ]
        );
        assert_eq!(args.nudge, Some([-10.0, 4.5]));
        assert_eq!(args.resize, Some([Some(640.0), None]));
        assert!(args.hide && !args.show && !args.delete && args.dry_run && args.json);

        let patch = style_patch(&args);
        assert_eq!(patch.selector.as_deref(), Some(".hero-title"));
        assert_eq!(patch.visible, Some(false));
        assert_eq!(patch.delete, None);
        let styles = patch.styles.unwrap();
        assert_eq!(styles["color"].as_deref(), Some("#ff5a1f"));
        assert_eq!(styles["opacity"], None);

        let Command::Patch(args) = parse(&["patch", "a.html", "--selector", "h1", "--delete"])
        else {
            panic!("expected patch");
        };
        assert_eq!(style_patch(&args).delete, Some(true));
        let Command::Patch(args) = parse(&["patch", "a.html", "--selector", "h1", "--show"]) else {
            panic!("expected patch");
        };
        assert_eq!(style_patch(&args).visible, Some(true));
        let Command::Patch(args) =
            parse(&["patch", "a.html", "--selector", "h1", "--resize", ",360"])
        else {
            panic!("expected patch");
        };
        assert_eq!(args.resize, Some([None, Some(360.0)]));

        use clap::error::ErrorKind;
        assert_eq!(
            parse_err(&["patch", "a.html", "--selector", "h1"]),
            ErrorKind::MissingRequiredArgument,
            "an edit is required"
        );
        assert_eq!(
            parse_err(&["patch", "a.html", "--text", "x"]),
            ErrorKind::MissingRequiredArgument,
            "--selector is required"
        );
        assert_eq!(
            parse_err(&["patch", "a.html", "--selector", "h1", "--hide", "--show"]),
            ErrorKind::ArgumentConflict
        );
        assert_eq!(
            parse_err(&[
                "patch",
                "a.html",
                "--selector",
                "h1",
                "--delete",
                "--text",
                "x"
            ]),
            ErrorKind::ArgumentConflict
        );
        for bad in [
            &["patch", "a.html", "--selector", "h1", "--nudge", "10"][..],
            &["patch", "a.html", "--selector", "h1", "--nudge", "a,b"],
            &["patch", "a.html", "--selector", "h1", "--resize", ","],
            &["patch", "a.html", "--selector", "h1", "--resize", "-5,10"],
            &["patch", "a.html", "--selector", "h1", "--style", "color"],
            &["patch", "a.html", "--selector", "h1", "--style", "=red"],
        ] {
            assert_eq!(parse_err(bad), ErrorKind::ValueValidation, "{bad:?}");
        }
    }

    #[test]
    fn api_flags() {
        let Command::Api(args) = parse(&["api", "board.get"]) else {
            panic!("expected api");
        };
        assert_eq!(args.op, "board.get");
        assert_eq!(args.body, None);
        if env_unset("NAPKIN_URL") {
            assert_eq!(args.url, DEFAULT_URL);
        }
        if env_unset("NAPKIN_PROJECT") {
            assert_eq!(args.project, "default");
        }
        if env_unset("NAPKIN_AGENT") {
            assert_eq!(args.agent, None);
        }
        if env_unset("NAPKIN_TOKEN") {
            assert_eq!(args.token, None);
        }

        let Command::Api(args) = parse(&[
            "api",
            "artboard.inspect",
            r#"{"cardId": "1A", "selector": ".hero-title"}"#,
            "--url",
            "http://127.0.0.1:5000/",
            "--project",
            "demo",
            "--agent",
            "Claude",
            "--token",
            "api-secret",
        ]) else {
            panic!("expected api");
        };
        assert_eq!(
            args.body.as_deref(),
            Some(r#"{"cardId": "1A", "selector": ".hero-title"}"#)
        );
        assert_eq!(args.project, "demo");
        assert_eq!(args.agent.as_deref(), Some("Claude"));
        assert_eq!(args.token.as_deref(), Some("api-secret"));
        assert_eq!(
            api_url(&args.url, "artboard.inspect", &args.project)
                .unwrap()
                .as_str(),
            "http://127.0.0.1:5000/api/artboard.inspect?project=demo"
        );
        assert_eq!(
            parse_err(&["api"]),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn loopback_url_detection() {
        for local in [
            "http://127.0.0.1:4318/api/board.get",
            "http://127.0.0.2:4318/api/board.get",
            "http://localhost:4318/api/board.get",
            "http://sub.localhost:4318/api/board.get",
            "http://[::1]:4318/api/board.get",
        ] {
            let url = reqwest::Url::parse(local).unwrap();
            assert!(is_loopback_url(&url), "expected loopback: {local}");
        }
        for remote in [
            "https://canvas.example.com/api/board.get",
            "http://10.0.0.5:4318/api/board.get",
            "http://0.0.0.0:4318/api/board.get",
        ] {
            let url = reqwest::Url::parse(remote).unwrap();
            assert!(!is_loopback_url(&url), "expected non-loopback: {remote}");
        }
    }

    #[test]
    fn api_ops_and_bodies() {
        assert_eq!(normalize_op("board.get").unwrap(), "board.get");
        assert_eq!(normalize_op("board_get").unwrap(), "board.get");
        assert_eq!(normalize_op("artboard_shot").unwrap(), "artboard.shot");
        assert_eq!(normalize_op("/api/agent.claim").unwrap(), "agent.claim");
        assert!(normalize_op("../etc/passwd").is_err());
        assert!(normalize_op("").is_err());

        assert_eq!(read_body(None).unwrap(), json!({}));
        assert_eq!(read_body(Some("  ")).unwrap(), json!({}));
        assert_eq!(
            read_body(Some(r#"{"seconds": 5}"#)).unwrap(),
            json!({ "seconds": 5 })
        );
        assert!(read_body(Some("[1, 2]")).is_err());
        assert!(read_body(Some("{oops")).is_err());

        assert_eq!(
            api_timeout("mention.wait", &json!({ "seconds": 10 })),
            Duration::from_secs(40)
        );
        assert_eq!(
            api_timeout("events.wait", &json!({ "seconds": 100_000 })),
            Duration::from_secs(canvas_mcp::tools::MAX_WAIT_SECONDS + 30)
        );
        assert_eq!(
            api_timeout("export.pdf", &json!({})),
            Duration::from_secs(600)
        );
        assert_eq!(
            api_timeout("board.get", &json!({})),
            Duration::from_secs(120)
        );
    }

    #[test]
    fn bench_flags() {
        let Command::Bench(args) = parse(&["bench"]) else {
            panic!("expected bench");
        };
        assert_eq!(args.deck, PathBuf::from("examples/demo-deck"));
        assert_eq!((args.slides, args.frames, args.json), (20, 240, false));

        let Command::Bench(args) = parse(&[
            "bench",
            "--deck",
            "/tmp/deck",
            "--slides",
            "50",
            "--frames",
            "600",
            "--json",
        ]) else {
            panic!("expected bench");
        };
        assert_eq!(args.deck, PathBuf::from("/tmp/deck"));
        assert_eq!((args.slides, args.frames, args.json), (50, 600, true));
        assert_eq!(
            parse_err(&["bench", "--slides", "0"]),
            clap::error::ErrorKind::ValueValidation
        );
    }

    #[test]
    fn stats_use_nearest_rank_percentiles() {
        let samples: Vec<f64> = (1..=100).map(f64::from).collect();
        let s = Stats::of(&samples);
        assert_eq!(s.n, 100);
        assert!((s.mean - 50.5).abs() < 1e-9);
        assert_eq!((s.p50, s.p95, s.p99), (50.0, 95.0, 99.0));
        assert_eq!((s.min, s.max), (1.0, 100.0));
        let one = Stats::of(&[7.0]);
        assert_eq!((one.p50, one.p99), (7.0, 7.0));
        assert_eq!(Stats::of(&[]).n, 0);
        assert_eq!(Stats::of(&[f64::NAN, 2.0]).n, 1);
        let json = s.json("Ms");
        assert_eq!(json["p95Ms"], json!(95.0));
    }

    #[test]
    fn crop_snaps_out_and_clips_to_viewport() {
        assert_eq!(
            crop_rect(Rect::new(10.4, 20.6, 100.2, 50.0), [1920, 1080]),
            Some(Rect::new(10.0, 20.0, 101.0, 51.0))
        );
        assert_eq!(
            crop_rect(Rect::new(1900.0, -10.0, 100.0, 40.0), [1920, 1080]),
            Some(Rect::new(1900.0, 0.0, 20.0, 30.0))
        );
        assert_eq!(
            crop_rect(Rect::new(3000.0, 0.0, 10.0, 10.0), [1920, 1080]),
            None
        );
        assert_eq!(
            crop_rect(Rect::new(f64::NAN, 0.0, 10.0, 10.0), [1920, 1080]),
            None
        );
    }

    #[test]
    fn diff_shows_whole_touched_lines() {
        let before = "<p>\n  <h1 class=\"t\">Hello</h1>\n</p>\n";
        let start = before.find("Hello").unwrap();
        let old = ByteSpan::new(start, start + 5);
        let after = before.replace("Hello", "Привет");
        let new = ByteSpan::new(start, start + "Привет".len());
        assert_eq!(span_lines(before, old), (2, "  <h1 class=\"t\">Hello</h1>"));
        let diff = render_diff(before, old, &after, new);
        assert_eq!(
            diff,
            "-    2 |   <h1 class=\"t\">Hello</h1>\n+    2 |   <h1 class=\"t\">Привет</h1>\n"
        );
        // Spans at the very start/end of a document are fine.
        assert_eq!(span_lines("abc", ByteSpan::new(0, 3)), (1, "abc"));
        assert_eq!(span_lines("a\n", ByteSpan::new(2, 2)), (2, ""));
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or_default();
            let dir = std::env::temp_dir()
                .join(format!("canvas-cli-{tag}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn patch_writes_a_one_line_diff_and_dry_run_writes_nothing() {
        let tmp = TempDir::new("patch");
        let file = tmp.0.join("slide.html");
        let html = "<!doctype html>\n<html>\n<body>\n  <h1 class=\"title\"   data-x=\"1\">Старт</h1>\n  <p class=\"lead\">Keep   this   spacing</p>\n</body>\n</html>\n";
        std::fs::write(&file, html).unwrap();
        let file_arg = file.to_string_lossy().into_owned();

        let Command::Patch(args) = parse(&[
            "patch",
            file_arg.as_str(),
            "--selector",
            ".title",
            "--text",
            "Готово",
            "--dry-run",
        ]) else {
            panic!("expected patch");
        };
        run_patch(args).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            html,
            "dry run wrote"
        );

        let Command::Patch(args) = parse(&[
            "patch",
            file_arg.as_str(),
            "--selector",
            ".title",
            "--text",
            "Готово",
        ]) else {
            panic!("expected patch");
        };
        run_patch(args).unwrap();
        let patched = std::fs::read_to_string(&file).unwrap();
        assert_eq!(patched, html.replace("Старт", "Готово"));
        let changed: Vec<(&str, &str)> = html
            .lines()
            .zip(patched.lines())
            .filter(|(a, b)| a != b)
            .collect();
        assert_eq!(changed.len(), 1, "exactly one line changes");

        let Command::Patch(args) = parse(&[
            "patch",
            file_arg.as_str(),
            "--selector",
            ".lead",
            "--style",
            "color=#ff5a1f",
        ]) else {
            panic!("expected patch");
        };
        run_patch(args).unwrap();
        // A new `style` attribute is inserted; the odd spacing elsewhere is left alone.
        let styled = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            styled,
            patched.replace(
                "<p class=\"lead\">",
                "<p class=\"lead\" style=\"color: #ff5a1f;\">"
            )
        );

        let Command::Patch(args) = parse(&[
            "patch",
            file_arg.as_str(),
            "--selector",
            ".missing",
            "--hide",
        ]) else {
            panic!("expected patch");
        };
        assert!(run_patch(args).is_err());
    }

    #[test]
    fn peak_rss_is_reported() {
        let mb = peak_rss_mb().expect("peak RSS");
        assert!(mb > 1.0 && mb < 1_000_000.0, "{mb} MB");
    }
}
