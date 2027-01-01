//! Beacon desktop application.
//!
//!   beacon                       interactive window
//!   beacon --snapshot out.png    headless: render one frame of the whole window and save it
//!     [--cmd "<command line>"] [--wait-ms N] [--size WxH] [--tabs N] [--active N]
//!     [--hover X,Y] [--shader on|off] [--feed file] [--palette "query"] [--settings page] [--scroll rows] [--select c1,r1,c2,r2] [--vi keys] [--split rdhjkl] [--scale N]
//!
//!   beacon --settings <page>       open the settings with the window, on that page (appearance, colours, ...)
//!   beacon --session <name>        a window on the session of that name, made if there is none
//!   beacon --host <machine>        a window on the sessions of another machine, over SSH: a host as
//!     ssh takes it, with Beacon of the same version there. Also with --session, and for mcp and ctl
//!   beacon --bridge [--pipe name] [--sessions dir]  the other end of that, on the machine
//!   beacon --pane <id>             a window without bars for that pane alone, which leaves the
//!     window that showed it; where it has one already, that one comes forward
//!   beacon --profile <name>        a window with the settings of that profile (see profiles.rs)
//!   beacon -e <program> [args]     a window that runs that program and closes when it ends
//!     [--app-id <id>] [--title <title>] [--working-directory <dir>]   for launchers; also without -e
//!   beacon --daemon [--pipe name] [--sessions dir]  the session daemon (normally started by a window)
//!   beacon --take-over <pipe> [--pipe name] [--sessions dir]  have this program be the daemon in place
//!     of the one on <pipe>, with all its shells as they are
//!   beacon --end-sessions          end every shell the session daemon holds
//!   beacon ctl <command>           script the session daemon (see ctl.rs)
//!   beacon mcp                     serve the panes to agents as MCP tools (see mcp.rs)
//!   beacon agent <name>            start an agent in a git worktree of its own (see agent.rs)
//!
//! Settings come from the config file (see config.example.toml);
//! `--config <file>` picks another one and `--config-path` prints the
//! default location. These flags override the file:
//!   --vertical-tabs             open the workspace sidebar
//!   --no-status-bar             hide the terminal status bar
//!   --focus-mode                nothing but the terminal in the window (F11 shows the rest)
//!   --opacity 0.0..1.0           window and terminal background opacity
//!   --tab-opacity 0.0..1.0       opacity of the active tab's highlight
//!   --backdrop none|mica|acrylic|tabbed   what the OS draws behind it (Windows 11)
//!   --backend vulkan|dx12        override the graphics backend
//!   --pos X,Y                    initial window position (interactive only)
//!
//! Shortcuts are listed in config.example.toml and can be changed in the
//! `[keys]` section of the config file. Hold Shift to keep the mouse from a
//! program that tracks it.

// No console window of its own on Windows; output still reaches the
// terminal or pipe it was started from.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod agent;
mod caption;
mod config;
mod ctl;
mod effects;
mod integration;
mod keymap;
mod keys;
mod launch;
#[cfg(target_os = "macos")]
mod macos;
mod mcp;
mod pane_window;
mod panes;
mod profiles;
mod import;
mod review;
mod settings;
mod shell;
#[cfg(test)]
mod testing;
mod theme;
mod update;
mod watchdog;

use beacon_render::Renderer;
use beacon_vt::{KeyAction, KeyInput, mods, vi::ViKey};
use panes::{Dir, Move};
use shell::{Action, EditKey, Shell};
use config::Config;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;
use keys::Keymap;
use theme::Backdrop;
use std::{
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use winit::{
    application::ApplicationHandler,
    event::{ElementState, Ime, MouseButton, MouseScrollDelta, WindowEvent},
    event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy},
    keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey},
    platform::modifier_supplement::KeyEventExtModifierSupplement,
    window::{CursorIcon, ResizeDirection, Window, WindowId},
};

/// A graphics instance made from `desc`, a surface on `window` if one
/// is given, and the adapter to draw on it with. If there is no such
/// adapter, all of it is made again allowing adapters whose drivers are
/// not yet certified conformant, which wgpu otherwise hides: Linux on
/// Apple silicon, for one, has only such a driver. A conformant one is
/// used wherever there is one.
fn gpu(desc: impl Fn() -> wgpu::InstanceDescriptor, window: Option<&Arc<Window>>) -> (wgpu::Instance, Option<wgpu::Surface<'static>>, wgpu::Adapter) {
    let mut lenient = false;
    loop {
        let mut d = desc();
        if lenient {
            d.flags |= wgpu::InstanceFlags::ALLOW_UNDERLYING_NONCOMPLIANT_ADAPTER;
        }
        let instance = wgpu::Instance::new(d);
        let surface = window.map(|w| instance.create_surface(w.clone()).unwrap());
        let options = wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, compatible_surface: surface.as_ref(), ..Default::default() };
        match pollster::block_on(instance.request_adapter(&options)) {
            Ok(adapter) => return (instance, surface, adapter),
            Err(e) if lenient => panic!("no GPU adapter: {e:?}"),
            Err(_) => lenient = true,
        }
    }
}

/// The graphics instance a window is drawn with: on `backend` if one
/// was asked for.
fn window_instance(backend: Option<wgpu::Backends>) -> wgpu::InstanceDescriptor {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    if let Some(backends) = backend {
        desc.backends = backends;
    }
    // The DX12 backend alone gives Windows the see-through swap chain
    // the window is made for: see `resumed`.
    #[cfg(windows)]
    {
        if backend.is_none() {
            desc.backends = wgpu::Backends::DX12;
        }
        desc.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
    }
    desc
}

async fn device(adapter: &wgpu::Adapter) -> (wgpu::Device, wgpu::Queue) {
    let (device, queue) = adapter.request_device(&wgpu::DeviceDescriptor { required_features: adapter.features() & wgpu::Features::DUAL_SOURCE_BLENDING, ..Default::default() }).await.expect("no GPU device");
    (device, queue)
}

/// Compile the shaders the settings name, if any, and put them to use.
/// A problem with one is reported, and the effects in use stay in place.
fn load_shader(config: &Config, device: &wgpu::Device, renderer: &mut Renderer) -> Option<String> {
    let mut shaders = Vec::new();
    for file in config.shader_files() {
        let effect = effects::named(file);
        let source = match (effect, config.shader_path(file)) {
            // One that comes with the program, by name.
            (Some(Some(effect)), _) => Ok((effect.source.to_string(), file.clone())),
            (Some(None), _) => Err(("There is no built-in effect of that name.".to_string(), file.clone())),
            (None, Some(path)) => std::fs::read_to_string(&path).map(|source| (source, path.clone())).map_err(|e| (e.to_string(), path)),
            (None, None) => continue,
        };
        match source.and_then(|(source, shown)| renderer.compile_custom_shader(device, &source).map_err(|e| (e, shown))) {
            Ok(mut shader) => {
                if let Some(Some(effect)) = effect {
                    shader.motion = effect.motion();
                }
                shaders.push(shader);
            }
            Err((e, shown)) => return Some(format!("Shader {}\n{e}\nThe effect is unchanged.", shown.display())),
        }
    }
    renderer.set_custom_shaders(shaders);
    None
}

/// How `program`, a Beacon, is started as the daemon on `pipe`.
fn daemon_of(program: PathBuf, pipe: &str, kept: Option<PathBuf>) -> beacon_mux::Launch {
    let mut args = vec!["--daemon".into(), "--pipe".into(), pipe.into()];
    // The user's own daemon writes its sessions down; one on a pipe of
    // its own does where it is told to (`--sessions`).
    let kept = if pipe == beacon_mux::default_pipe() { kept_dir() } else { kept };
    if let Some(dir) = kept {
        args.extend(["--sessions".into(), dir.to_string_lossy().into_owned()]);
    }
    beacon_mux::Launch { program, args }
}

/// Have `program`, a Beacon, take the shells of the daemon on `from` and
/// be the daemon on `to` in its place.
fn take_over(from: &str, program: PathBuf, to: &str, kept: Option<PathBuf>) -> std::io::Result<()> {
    let mut launch = daemon_of(program, to, kept);
    launch.args.push("--resume".into());
    beacon_mux::hand_over(from, &launch, to, true)
}

/// Where the session daemon writes down its sessions, for them to come
/// back after a restart of the computer.
fn kept_dir() -> Option<std::path::PathBuf> {
    let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    if cfg!(windows) {
        return Some(var("LOCALAPPDATA")?.join("Beacon"));
    }
    Some(var("XDG_STATE_HOME").or_else(|| Some(var("HOME")?.join(".local/state")))?.join("beacon"))
}

/// Connect the shell to the session daemon if the settings ask for it,
/// and open what it has: the previous window's tabs, or one new tab.
/// The session daemon's pipe, and how to start the daemon on it.
fn daemon(config: &Config) -> Option<(String, beacon_mux::Launch)> {
    let pipe = config.session.pipe.clone().unwrap_or_else(beacon_mux::default_pipe);
    match std::env::current_exe() {
        Ok(program) => {
            let launch = daemon_of(program, &pipe, config.session.kept.clone());
            Some((pipe, launch))
        }
        Err(e) => {
            eprintln!("beacon: cannot find this program to start the session daemon: {e}");
            None
        }
    }
}

/// `args` with a machine named by `--host` as the pipe there.
fn with_host(mut args: Vec<String>) -> Result<Vec<String>, String> {
    while let Some(at) = args.iter().position(|a| a == "--host") {
        let host = args.get(at + 1).cloned().unwrap_or_default();
        let pipe = beacon_mux::pipe_on(&host).ok_or_else(|| format!("{host:?} is not the name of a machine"))?;
        args.splice(at..(at + 2).min(args.len()), ["--pipe".to_string(), pipe]);
    }
    Ok(args)
}

fn open_tabs(shell: &mut Shell, config: &Config, launch: &launch::Launch) {
    if config.session.persist
        && let Some((pipe, launch)) = daemon(config)
    {
        if let Some(name) = &config.session.attach {
            shell.attach = name.clone();
        }
        shell.connect_sessions(&pipe, launch);
    }
    if launch.command.is_some() {
        shell.new_tab_in(launch.command.as_deref(), launch.dir.as_deref());
    } else if !shell.restore_sessions() && (launch.dir.is_some() || !shell.open_layout()) {
        shell.new_tab_in(None, launch.dir.as_deref());
    }
}

// ---------------------------------------------------------------- headless

struct SnapshotArgs {
    path: String,
    wait: Duration,
    size: (u32, u32),
    tabs: usize,
    active: Option<usize>,
    hover: Option<(f32, f32)>,
    /// Bytes fed straight to the active terminal, bypassing the PTY.
    feed: Option<Vec<u8>>,
    /// Open the command palette with this query typed in.
    palette: Option<String>,
    /// Open the settings dialog on this page; a trailing + opens the page's pop-up part.
    settings: Option<String>,
    /// Show the agents sidebar, with the tabs named as these agents
    /// (name or name:status, comma separated; empty for no agents).
    agents: Option<String>,
    /// Show what the agents have changed.
    review: bool,
    /// Over that, ask whether to "merge" or "remove" the agent shown, or
    /// what to do about a "conflict".
    ask: Option<String>,
    /// Display scale factor to draw at.
    scale: f32,
    /// Also show an informational notice.
    notice: bool,
    /// Startup problems, shown as notices.
    problems: Vec<String>,
    /// Rows to scroll up into the scrollback before the final frame.
    scroll: isize,
    /// Select from one viewport cell to another: col, row, col, row.
    select: Option<[u16; 4]>,
    /// Splits to make in the active tab: 'r' right, 'd' down, and
    /// 'h' 'j' 'k' 'l' to move focus left, down, up, right.
    split: String,
    config: Config,
    launch: launch::Launch,
}

fn snapshot(a: SnapshotArgs) {
    let (_instance, _, adapter) = gpu(wgpu::InstanceDescriptor::new_without_display_handle, None);
    let (device, queue) = pollster::block_on(device(&adapter));
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = Renderer::new(&device, format);
    if let Some(problem) = load_shader(&a.config, &device, &mut renderer) {
        eprintln!("beacon: {problem}");
    }
    let mut shell = Shell::new(&a.config, a.scale, Arc::new(|| {}));
    let keymap = Keymap::new(&a.config.keys).0;
    shell.hints = keymap.hints();
    shell.bindings = keymap.bindings();
    shell.config_file = Config::path(explicit_config(&std::env::args().collect::<Vec<_>>()).as_deref()).map(|p| p.display().to_string()).unwrap_or_default();
    open_tabs(&mut shell, &a.config, &a.launch);
    println!("tabs at start: {}{}", shell.tabs.len(), if shell.persistent() { " (session daemon)" } else { "" });
    for _ in 1..a.tabs {
        shell.new_tab(None);
    }
    if let Some(i) = a.active {
        shell.select(i);
    }
    shell.pointer = a.hover;

    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("snapshot"),
        size: wgpu::Extent3d { width: a.size.0, height: a.size.1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = target.create_view(&Default::default());

    // First frame sizes the terminals to the pane; then let the shells run.
    shell.render(&device, &queue, &mut renderer, &view, a.size, 0.0);
    for step in a.split.chars() {
        // Lay out between steps so directional focus sees real rectangles.
        shell.render(&device, &queue, &mut renderer, &view, a.size, 0.0);
        match step {
            'r' => shell.split(Dir::Right),
            'd' => shell.split(Dir::Down),
            'h' => shell.focus_move(Move::Left),
            'j' => shell.focus_move(Move::Down),
            'k' => shell.focus_move(Move::Up),
            'l' => shell.focus_move(Move::Right),
            'z' => shell.toggle_zoom(),
            '+' => shell.zoom_font(Some(4.0)),
            other => panic!("unknown --split step {other}"),
        }
    }
    if let Some(bytes) = &a.feed {
        if let Some(s) = shell.active_session() {
            s.term.write(bytes);
        }
    } else {
        let deadline = Instant::now() + a.wait;
        while Instant::now() < deadline {
            shell.pump();
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    if a.scroll != 0
        && let Some(s) = shell.active_session()
    {
        s.term.scroll_rows(-a.scroll);
    }
    if let Some([c1, r1, c2, r2]) = a.select
        && let Some(s) = shell.active_session()
    {
        let m = (10.0, 21.0); // only the cell indices matter here
        let geometry = beacon_vt::SelectGeometry { columns: 500, cell_width: 10, padding_left: 0, height: 10_000 };
        let at = |c: u16, r: u16, dx: f32| beacon_vt::SelectPoint { col: c, row: r, x: c as f32 * m.0 + dx, y: r as f32 * m.1 + 5.0 };
        s.term.select_press(at(c1, r1, 1.0), 1);
        s.term.select_drag(at(c2, r2, 9.0), geometry, false);
        s.term.select_release(at(c2, r2, 9.0));
        println!("selected: {:?}", s.term.selection_text());
    }
    let args: Vec<String> = std::env::args().collect();
    // Keys typed in the vi mode.
    if let Some(keys) = flag(&args, "--vi") {
        shell.toggle_vi();
        for c in keys.chars() {
            shell.vi_key(ViKey::Char(c));
        }
    }
    if let Some(words) = flag(&args, "--find") {
        shell.open_find();
        shell.text(&words);
    }
    // As if Ctrl were held with the pointer where --hover put it.
    if args.iter().any(|a| a == "--ctrl") {
        shell.mouse(beacon_vt::MouseAction::Motion, None, beacon_vt::mods::CTRL);
        println!("link: {}", shell.over_link());
    }
    // A name and a colour for the tab in view, and the menu of a tab.
    let number = shell.tabs.get(shell.active).map(|_| shell.active + 1).unwrap_or_default();
    if let Some(name) = flag(&args, "--tab-name") {
        shell.name_tab(number, &name);
    }
    if let Some(color) = flag(&args, "--tab-color") {
        shell.color_tab(number, u32::from_str_radix(color.trim_start_matches('#'), 16).ok());
    }
    if let Some(index) = flag(&args, "--tab-menu").and_then(|n| n.parse().ok()) {
        shell.render(&device, &queue, &mut renderer, &view, a.size, 0.0);
        shell.show_tab_menu(index);
    }
    for problem in &a.problems {
        shell.notify(problem, true);
    }
    if a.notice {
        shell.notify("Settings reloaded", false);
    }
    if let Some(query) = &a.palette {
        // "sessions:words" opens the list of sessions instead of the commands.
        match query.strip_prefix("sessions:") {
            Some(words) => {
                shell.prompt_sessions();
                shell.text(words);
            }
            None => {
                shell.toggle_palette();
                shell.text(query);
            }
        }
    }
    if let Some(names) = &a.agents {
        shell.sidebar = true;
        for (index, entry) in names.split(',').filter(|n| !n.is_empty()).enumerate() {
            let (name, status) = entry.split_once(':').unwrap_or((entry, "idle"));
            let status = [beacon_vt::Status::Idle, beacon_vt::Status::Busy, beacon_vt::Status::Waiting].into_iter().find(|s| s.name() == status).unwrap_or_default();
            shell.label_tab(index, name, status);
        }
    }
    if a.review {
        // One frame to learn the window size, then the view over it.
        shell.render(&device, &queue, &mut renderer, &view, a.size, 0.0);
        shell.show_review();
        if let Some(what) = &a.ask {
            if what == "conflict" {
                shell.review_ask_conflict(&["src/login.rs", "src/session.rs"]);
            } else {
                shell.review_ask(what == "remove");
            }
        }
    }
    if let Some(page) = &a.settings {
        // One frame to learn the window size, then the dialog over it.
        shell.render(&device, &queue, &mut renderer, &view, a.size, 0.0);
        shell.show_settings(page);
    }
    let t = Instant::now();
    shell.render(&device, &queue, &mut renderer, &view, a.size, 0.0);
    let frame_time = t.elapsed();

    let row = (a.size.0 * 4).div_ceil(256) * 256;
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("readback"),
        size: (row * a.size.1) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: &target, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(a.size.1) } },
        wgpu::Extent3d { width: a.size.0, height: a.size.1, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    let (tx, rx) = mpsc::channel();
    buf.slice(..).map_async(wgpu::MapMode::Read, move |r| tx.send(r).unwrap());
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    rx.recv().unwrap().unwrap();
    let data = buf.slice(..).get_mapped_range().unwrap();
    let mut pixels = Vec::with_capacity((a.size.0 * a.size.1 * 4) as usize);
    for y in 0..a.size.1 {
        let s = (y * row) as usize;
        pixels.extend_from_slice(&data[s..s + (a.size.0 * 4) as usize]);
    }
    // The frame is premultiplied alpha; PNG stores straight alpha.
    for px in pixels.as_chunks_mut::<4>().0 {
        let alpha = px[3] as u32;
        if alpha > 0 && alpha < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    let file = std::io::BufWriter::new(std::fs::File::create(&a.path).expect("create png"));
    let mut enc = png::Encoder::new(file, a.size.0, a.size.1);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&pixels).unwrap();

    let info = adapter.get_info();
    println!("adapter: {} ({:?})  tabs: {}  frame (cpu side): {frame_time:?}", info.name, info.backend, shell.tabs.len());
    println!("wrote {}", a.path);
}

// ------------------------------------------------------------- interactive

struct Gfx {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// The window's size in pixels. The surface can be larger: see `roomy`.
    size: (u32, u32),
    /// Whether the surface is kept as large as the screen. Remaking a
    /// see-through window's surface empties it for a frame, which shows
    /// as the whole window blinking while it is resized; a surface with
    /// room to spare is not remade. Only the composition swap chain
    /// shows a surface at its own size whatever the window's.
    roomy: bool,
    /// Kept for the settings window, whose surface they make.
    instance: wgpu::Instance,
    adapter: wgpu::Adapter,
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: Renderer,
    shell: Shell,
    /// The window the settings dialog is in, while it is open.
    settings: Option<SettingsWindow>,
    /// Where the window's title bar and edges are, for the system.
    caption: Arc<Mutex<caption::Regions>>,
}

/// The settings dialog's own window. It keeps its size whatever the
/// terminal window's, and is drawn by the terminal window's renderer.
struct SettingsWindow {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    size: (u32, u32),
    caption: Arc<Mutex<caption::Regions>>,
}

/// The size the settings window opens at, and the least it can be made.
const SETTINGS_SIZE: (f64, f64) = (940.0, 680.0);
const SETTINGS_LEAST: (f64, f64) = (640.0, 420.0);

/// How long to leave it before asking again for a frame that was not to be had.
const FRAME_RETRY: std::time::Duration = std::time::Duration::from_millis(250);

/// The effect files the settings name, and when each was last changed.
type Effects = (Vec<PathBuf>, Vec<Option<SystemTime>>);

/// The frame to draw a window's next picture into, if one is to be had.
/// When none is, the window is asked to draw again: at once after its
/// surface was set up anew, else at the time put in `retry`.
fn next_frame(surface: &wgpu::Surface, device: &wgpu::Device, config: &wgpu::SurfaceConfiguration, window: &Window, retry: &mut Option<Instant>) -> Option<wgpu::SurfaceTexture> {
    match surface.get_current_texture() {
        wgpu::CurrentSurfaceTexture::Success(f) | wgpu::CurrentSurfaceTexture::Suboptimal(f) => Some(f),
        wgpu::CurrentSurfaceTexture::Outdated => {
            surface.configure(device, config);
            window.request_redraw();
            None
        }
        // No frame is to be had: the window is hidden or covered, or
        // the wait for one ran out, which takes a second each time.
        // Asking again at once would spend every second waiting and
        // leave the window deaf to everything else, so ask again in
        // a while.
        other => {
            if matches!(other, wgpu::CurrentSurfaceTexture::Lost) {
                surface.configure(device, config);
            }
            *retry = Some(Instant::now() + FRAME_RETRY);
            None
        }
    }
}

struct App {
    /// When to try again to draw, after a frame was not to be had.
    retry: Option<Instant>,
    args: Vec<String>,
    /// What the launcher asked of this window.
    launch: launch::Launch,
    /// Files the watcher thread checks, and its signal that one changed.
    watched: Arc<Mutex<Vec<PathBuf>>>,
    reload: Arc<AtomicBool>,
    /// Problems found before there was a window to show them in.
    problems: Vec<String>,
    proxy: EventLoopProxy<()>,
    config: Config,
    keymap: Keymap,
    backend: Option<wgpu::Backends>,
    /// Initial window position in physical pixels, if given.
    position: Option<(i32, i32)>,
    gfx: Option<Gfx>,
    modifiers: ModifiersState,
    last_title_click: Option<Instant>,
    started: Instant,
    /// The config file as the settings dialog last wrote it, so the
    /// file watcher's report of that write is not taken for a new change.
    own_write: Option<String>,
    /// The effects last compiled, as the settings named them and as
    /// their files were then, and what was wrong with them if anything.
    effects: Option<(Effects, Option<String>)>,
    /// The problems the settings had when they were last read.
    told: Vec<String>,
    /// Keys held whose press went to the program in the terminal: the
    /// release of any other key is not for it either.
    held: Vec<PhysicalKey>,
    /// An update is in place: what to start once the window has closed.
    restart: Option<update::Next>,
}

fn mod_bits(modifiers: ModifiersState) -> u16 {
    let mut m = 0;
    for (on, bit) in [(modifiers.shift_key(), mods::SHIFT), (modifiers.control_key(), mods::CTRL), (modifiers.alt_key(), mods::ALT), (modifiers.super_key(), mods::SUPER)] {
        if on {
            m |= bit;
        }
    }
    m
}

fn copy_text(text: &str) {
    if let Ok(mut c) = arboard::Clipboard::new() {
        let _ = c.set_text(text.to_owned());
    }
}

fn clipboard_text() -> Option<String> {
    arboard::Clipboard::new().and_then(|mut c| c.get_text()).ok().filter(|t| !t.is_empty())
}

/// The text a key press types, if it types any: control characters are
/// keys to act on, not text.
fn typed(event: &winit::event::KeyEvent) -> Option<&str> {
    event.text.as_deref().filter(|t| t.chars().all(|c| !c.is_control()))
}

/// Translate a winit key event into libghostty's terms.
fn key_input<'a>(event: &'a winit::event::KeyEvent, modifiers: ModifiersState) -> Option<KeyInput<'a>> {
    let PhysicalKey::Code(code) = event.physical_key else { return None };
    let action = match (event.state, event.repeat) {
        (ElementState::Released, _) => KeyAction::Release,
        (ElementState::Pressed, true) => KeyAction::Repeat,
        (ElementState::Pressed, false) => KeyAction::Press,
    };
    // Control characters are the encoder's job, not text.
    let text = typed(event);
    let unshifted = match event.key_without_modifiers() {
        Key::Character(s) => s.chars().next().unwrap_or('\0'),
        _ => '\0',
    };
    let mut m = mod_bits(modifiers);
    let mut consumed = 0;
    if let Some(t) = text {
        // AltGr arrives as Ctrl+Alt on Windows; when it produced text (for
        // example @ or # on a Turkish layout) it is not a shortcut.
        if m & (mods::CTRL | mods::ALT) == (mods::CTRL | mods::ALT) {
            m &= !(mods::CTRL | mods::ALT);
        }
        if m & mods::SHIFT != 0 && !t.starts_with(unshifted) {
            consumed |= mods::SHIFT;
        }
    }
    Some(KeyInput { key: keymap::ghostty_key(code), action, mods: m, consumed_mods: consumed, text, unshifted })
}

/// The editing or navigation key a key press is, for text fields and lists.
fn edit_key(key: &Key) -> Option<EditKey> {
    match key {
        Key::Named(NamedKey::Escape) => Some(EditKey::Escape),
        Key::Named(NamedKey::Enter) => Some(EditKey::Enter),
        Key::Named(NamedKey::ArrowUp) => Some(EditKey::Up),
        Key::Named(NamedKey::ArrowDown) => Some(EditKey::Down),
        Key::Named(NamedKey::ArrowLeft) => Some(EditKey::Left),
        Key::Named(NamedKey::ArrowRight) => Some(EditKey::Right),
        Key::Named(NamedKey::Home) => Some(EditKey::Home),
        Key::Named(NamedKey::End) => Some(EditKey::End),
        Key::Named(NamedKey::Backspace) => Some(EditKey::Backspace),
        Key::Named(NamedKey::Delete) => Some(EditKey::Delete),
        _ => None,
    }
}

/// A key as the vi mode takes it. `bound`: a shortcut has it, which goes
/// first but for the mode's own keys with Ctrl.
fn vi_key(event: &winit::event::KeyEvent, modifiers: ModifiersState, bound: bool) -> Option<ViKey> {
    if modifiers == ModifiersState::CONTROL
        && let Key::Character(text) = event.key_without_modifiers()
        && let Some(c) = text.chars().next().map(|c| c.to_ascii_lowercase())
        && beacon_vt::vi::CTRL_KEYS.contains(c)
    {
        return Some(ViKey::Ctrl(c));
    }
    if bound {
        return None;
    }
    // (AltGr is Ctrl and Alt on Windows, and types characters.)
    if let Some(c) = typed(event).filter(|_| modifiers.control_key() == modifiers.alt_key() && !modifiers.super_key()).and_then(|text| text.chars().next()) {
        return Some(ViKey::Char(c));
    }
    Some(match event.logical_key {
        Key::Named(NamedKey::ArrowLeft) => ViKey::Left,
        Key::Named(NamedKey::ArrowRight) => ViKey::Right,
        Key::Named(NamedKey::ArrowUp) => ViKey::Up,
        Key::Named(NamedKey::ArrowDown) => ViKey::Down,
        Key::Named(NamedKey::Home) => ViKey::Home,
        Key::Named(NamedKey::End) => ViKey::End,
        Key::Named(NamedKey::PageUp) => ViKey::PageUp,
        Key::Named(NamedKey::PageDown) => ViKey::PageDown,
        Key::Named(NamedKey::Enter) => ViKey::Enter,
        Key::Named(NamedKey::Escape) => ViKey::Escape,
        _ => return None,
    })
}

/// Which edge or corner of a borderless window the pointer is on, for
/// Beacon to resize the window from.
fn resize_direction(pos: (f32, f32), size: (u32, u32), border: f32) -> Option<ResizeDirection> {
    // macOS gives the window its own frame, which resizes it; Windows is
    // told where the edges are, and resizes it itself: see `caption`.
    if cfg!(any(target_os = "macos", windows)) {
        return None;
    }
    caption::edge_at(pos, (size.0 as f32, size.1 as f32), border)
}

/// How wide the edges of a borderless window are that resize it.
fn border_width(window: &Window) -> f32 {
    6.0 * window.scale_factor() as f32
}

fn resize_cursor(dir: ResizeDirection) -> CursorIcon {
    match dir {
        ResizeDirection::East | ResizeDirection::West => CursorIcon::EwResize,
        ResizeDirection::North | ResizeDirection::South => CursorIcon::NsResize,
        ResizeDirection::NorthWest | ResizeDirection::SouthEast => CursorIcon::NwseResize,
        ResizeDirection::NorthEast | ResizeDirection::SouthWest => CursorIcon::NeswResize,
    }
}

impl App {
    /// Read the settings again and apply what can change while running.
    /// A file with mistakes leaves everything as it is.
    fn reload_config(&mut self, quiet: bool) {
        watchdog::stage(watchdog::Stage::Settings);
        let mut config = match Config::read(explicit_config(&self.args).as_deref()) {
            Ok(config) => config,
            Err(e) => return self.report(&format!("{e}\nKeeping the current settings."), true),
        };
        apply_flags(&mut config, &self.args);
        let (keymap, mut problems) = Keymap::new(&config.keys);
        problems.extend(config.problems());
        self.keymap = keymap;
        if let Some(g) = &mut self.gfx {
            // Compiling the effects takes a while, and most changes to the
            // settings are not to them: it is done when which they are
            // changed, or one of their files did.
            let effects = (config.shader_files().into_iter().cloned().collect(), config.shader_paths().iter().map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok()).collect());
            if self.effects.as_ref().is_none_or(|(seen, _)| *seen != effects) {
                self.effects = Some((effects, load_shader(&config, &g.device, &mut g.renderer)));
            }
            problems.extend(self.effects.as_ref().and_then(|(_, problem)| problem.clone()));
            g.shell.apply_config(&config, config.font != self.config.font);
            if g.config.alpha_mode != wgpu::CompositeAlphaMode::PreMultiplied {
                g.shell.opacity = 1.0;
                if config.window.translucent() && !self.config.window.translucent() {
                    problems.push("This graphics backend cannot show a see-through window, so it stays solid.".into());
                }
            }
            if config.session.persist != self.config.session.persist
                && let Some((pipe, launch)) = daemon(&config)
            {
                g.shell.set_persist(config.session.persist, &pipe, launch);
            }
            if config.window.backdrop != self.config.window.backdrop {
                set_backdrop(&g.window, config.window.backdrop);
            }
            g.shell.hints = self.keymap.hints();
            g.shell.bindings = self.keymap.bindings();
            g.window.request_redraw();
            // The dialog shows the settings, and wears the theme.
            if let Some(w) = &g.settings {
                w.window.request_redraw();
            }
        }
        *self.watched.lock().unwrap() = watched_files(&config, &self.args);
        self.config = config;
        if problems.is_empty() && !quiet {
            self.report("Settings reloaded", false);
        }
        // A change made in the dialog says again only what it brought:
        // the same mistake is not told once for every step of a slider.
        let told = std::mem::replace(&mut self.told, problems.clone());
        for problem in problems.iter().filter(|p| !quiet || !told.contains(*p)) {
            self.report(problem, true);
        }
    }

    fn config_path(&self) -> Option<PathBuf> {
        Config::path(explicit_config(&self.args).as_deref())
    }

    /// Make the settings dialog's changes: write them to the config file
    /// and apply the file. The file stays the one place settings live.
    fn apply_edits(&mut self, mut edits: Vec<settings::Edit>) {
        // What the dialog asks to do with profiles is not a change to the file.
        let asks: Vec<(String, String)> = edits.iter().filter_map(|e| e.profile().map(|(what, name)| (what.to_string(), name.to_string()))).collect();
        edits.retain(|e| e.profile().is_none());
        for (what, name) in asks {
            self.profile(&what, &name);
        }
        if edits.is_empty() {
            return;
        }
        let Some(path) = self.config_path() else { return self.report("There is nowhere to save settings on this system.", true) };
        let old = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return self.report(&format!("Cannot read {}: {e}", path.display()), true),
        };
        let new = match settings::apply(&old, &edits) {
            Ok(new) => new,
            Err(e) => return self.report(&format!("Cannot change {}: {e}", path.display()), true),
        };
        if new == old {
            return;
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = std::fs::write(&path, &new) {
            return self.report(&format!("Cannot save {}: {e}", path.display()), true);
        }
        self.own_write = Some(new);
        self.reload_config(true);
    }

    /// Save the settings as a profile, load one or delete one.
    fn profile(&mut self, what: &str, name: &str) {
        let Some(path) = self.config_path() else { return self.report("There is nowhere to save settings on this system.", true) };
        // The look of another terminal, from its settings file `name`.
        if what == "import" {
            return self.import(&path, name);
        }
        let result = match what {
            "save" => profiles::save(&path, name).map(|_| format!("Saved the profile {name}.")),
            "delete" => profiles::delete(&path, name).map(|_| format!("Deleted the profile {name}.")),
            _ => profiles::load(&path, name, |text| Config::parse(text).map(|_| ()).map_err(|e| e.to_string())).map(|text| {
                self.own_write = Some(text);
                self.reload_config(true);
                format!("Loaded the profile {name}.")
            }),
        };
        match result {
            Ok(done) => self.report(&done, false),
            Err(e) => self.report(&e, true),
        }
        if let Some(g) = &mut self.gfx {
            g.shell.refresh_profiles();
        }
    }

    /// Bring over the look of the terminal whose settings file is
    /// `file`. What the settings were is kept as the last settings.
    fn import(&mut self, config: &std::path::Path, file: &str) {
        let Some(source) = import::sources().into_iter().find(|s| s.path == std::path::Path::new(file)) else { return self.report(&format!("{file} is no longer there."), true) };
        let found = match import::read(&source) {
            Ok(found) => found,
            Err(e) => return self.report(&e, true),
        };
        let notes = found.notes.join("\n");
        if found.is_empty() {
            return self.report(format!("Nothing in the settings of {} is something Beacon has a setting for.\n{notes}", source.kind.name()).trim_end(), true);
        }
        if let Err(e) = profiles::save(config, profiles::LAST) {
            return self.report(&e, true);
        }
        self.apply_edits(found.edits());
        self.report(format!("Brought over from {}: {}.\n{notes}", source.kind.name(), found.summary()).trim_end(), false);
        if let Some(g) = &mut self.gfx {
            g.shell.refresh_profiles();
        }
    }

    /// Draw the window now.
    fn draw(&mut self) {
        let Some(g) = &mut self.gfx else { return };
        watchdog::stage(watchdog::Stage::Output);
        g.shell.pump();
        let animating = g.shell.tick();
        watchdog::stage(watchdog::Stage::Frame);
        let Some(frame) = next_frame(&g.surface, &g.device, &g.config, &g.window, &mut self.retry) else { return };
        watchdog::stage(watchdog::Stage::Drawing);
        let view = frame.texture.create_view(&Default::default());
        g.shell.render(&g.device, &g.queue, &mut g.renderer, &view, g.size, self.started.elapsed().as_secs_f32());
        caption::update(&g.caption, g.shell.caption(border_width(&g.window)));
        // An input method shows what it offers by the cursor or the field.
        if let Some(r) = g.shell.take_ime_area() {
            g.window.set_ime_cursor_area(winit::dpi::PhysicalPosition::new(r.x, r.y), winit::dpi::PhysicalSize::new(r.w, r.h));
        }
        watchdog::stage(watchdog::Stage::Showing);
        g.window.pre_present_notify();
        g.queue.present(frame);
        watchdog::stage(watchdog::Stage::Events);
        if g.shell.take_again() || animating {
            g.window.request_redraw(); // the shader effect moves, or a drag is autoscrolling
        }
    }

    /// Tell the user something: in the window, and errors on the console too.
    fn report(&mut self, text: &str, error: bool) {
        if error {
            eprintln!("beacon: {text}");
        }
        if let Some(g) = &mut self.gfx {
            g.shell.notify(text, error);
            g.window.request_redraw();
        }
    }

    fn perform(&mut self, el: &ActiveEventLoop, action: Action) {
        let Some(g) = &mut self.gfx else { return };
        // What was typed into the palette, for actions that take it.
        let typed = g.shell.palette.as_ref().map(|p| p.input.text().to_string());
        // Running anything dismisses the palette, but for what has to
        // do with updating, where one command leads to the next: looking
        // for a version, then updating to it, or reading about it first.
        if !matches!(action, Action::TogglePalette | Action::CheckUpdates | Action::Update | Action::OpenRelease) {
            g.shell.palette = None;
        }
        if action != Action::TabMenuPress {
            g.shell.close_tab_menu();
        }
        match action {
            Action::TogglePalette => g.shell.toggle_palette(),
            Action::TabList => g.shell.tab_list(),
            Action::FocusMode => {
                g.shell.toggle_focus_mode();
                #[cfg(target_os = "macos")]
                macos::place_window_buttons(&g.window, shell::TITLE_BAR_HEIGHT as f64, g.shell.focus_mode);
            }
            Action::VerticalTabs => g.shell.toggle_vertical_tabs(),
            Action::PickPane(id) => g.shell.pick_pane(id),
            Action::ScrollBottom => {
                if let Some(session) = g.shell.active_session() {
                    session.term.scroll_to_bottom();
                }
            }
            Action::CopyDirectory => {
                if let Some(dir) = g.shell.current_directory() {
                    match arboard::Clipboard::new().and_then(|mut c| c.set_text(dir)) {
                        Ok(()) => g.shell.notify("Folder path copied", false),
                        Err(e) => g.shell.notify(&format!("Cannot copy the folder path: {e}"), true),
                    }
                }
            }
            Action::NextTab => g.shell.next_tab(1),
            Action::PrevTab => g.shell.next_tab(-1),
            Action::ToggleShader => g.shell.shader_on = !g.shell.shader_on,
            Action::NewTab => g.shell.new_tab(None),
            Action::SplitRight => g.shell.split(Dir::Right),
            Action::SplitDown => g.shell.split(Dir::Down),
            Action::ClosePane => g.shell.close_pane(),
            Action::FocusPane(towards) => g.shell.focus_move(towards),
            Action::SelectTab(i) => g.shell.select(i),
            Action::CloseTab(i) => g.shell.close_tab(i),
            Action::DismissNotice(i) => g.shell.dismiss_notice(i),
            Action::ZoomPane => g.shell.toggle_zoom(),
            Action::FontBigger => g.shell.zoom_font(Some(1.0)),
            Action::FontSmaller => g.shell.zoom_font(Some(-1.0)),
            Action::FontReset => g.shell.zoom_font(None),
            Action::CloseCurrentTab => g.shell.close_tab(g.shell.active),
            Action::Copy => {
                if let Some(text) = g.shell.selection_text() {
                    copy_text(&text);
                    // Copied is done with: the next Ctrl+C interrupts again.
                    g.shell.clear_selection();
                }
            }
            Action::Paste => {
                if let Some(text) = clipboard_text() {
                    g.shell.paste(&text);
                }
            }
            Action::ScrollPageUp => g.shell.scroll_pages(-1),
            Action::ScrollPageDown => g.shell.scroll_pages(1),
            Action::PrevPrompt => g.shell.scroll_prompts(-1),
            Action::NextPrompt => g.shell.scroll_prompts(1),
            // Windows moves the window from its title bar itself, and
            // handles a double click there: see `caption`. A click that
            // reaches here came before the bar was told of, and starting a
            // move from it could leave the window in the keyboard's move.
            Action::DragWindow if cfg!(windows) => {}
            Action::DragWindow => {
                let now = Instant::now();
                if self.last_title_click.is_some_and(|t| now - t < Duration::from_millis(400)) {
                    self.last_title_click = None;
                    g.window.set_maximized(!g.window.is_maximized());
                } else {
                    self.last_title_click = Some(now);
                    let _ = g.window.drag_window();
                }
            }
            Action::Minimize => g.window.set_minimized(true),
            Action::ToggleMaximize => g.window.set_maximized(!g.window.is_maximized()),
            Action::CloseWindow => el.exit(),
            // Asked for again while it is open, the dialog comes to the front.
            Action::ToggleSettings => match &g.settings {
                Some(w) => w.window.focus_window(),
                None => g.shell.toggle_settings(),
            },
            Action::NewAgent => g.shell.prompt_agent(),
            Action::StartAgent => {
                if let Some(name) = typed {
                    g.shell.start_agent(&name);
                }
            }
            Action::ToggleSidebar => g.shell.toggle_agents(),
            Action::Find => g.shell.open_find(),
            Action::ViMode => g.shell.toggle_vi(),
            Action::FindOlder => g.shell.find_step(true),
            Action::FindNewer => g.shell.find_step(false),
            Action::FindClose => g.shell.close_find(),
            Action::LoadProfile(n) => {
                if let Some(name) = g.shell.profiles.get(n).map(|p| p.name.clone()) {
                    self.profile("load", &name);
                    return;
                }
            }
            Action::Import(n) => {
                if let Some((_, file)) = g.shell.imports.get(n).cloned() {
                    self.profile("import", &file);
                    return;
                }
            }
            Action::Sessions => g.shell.prompt_sessions(),
            Action::NewSession => g.shell.switch_session(beacon_mux::ATTACH_NEW),
            Action::NewNamedSession => {
                if let Some(name) = typed {
                    g.shell.switch_session(name.trim());
                }
            }
            Action::AttachSession(n) => g.shell.attach_listed(n),
            Action::EndSession(n) => g.shell.prompt_end(n),
            Action::ConfirmEndSession(n) => g.shell.end_listed(n),
            Action::RenameSession => g.shell.prompt_rename(),
            Action::ApplyRename => {
                if let Some(name) = typed {
                    g.shell.rename_session(&name);
                }
            }
            Action::SelectAgent(n) => g.shell.select_agent(n),
            Action::Review => g.shell.toggle_review(),
            Action::ReviewRefresh => g.shell.review_load(),
            Action::ReviewPick(n) => g.shell.review_pick(n),
            Action::MergeAgent(n) => g.shell.prompt_agent_job(n, false),
            Action::ConfirmMergeAgent(n) => g.shell.merge_agent(n),
            Action::RemoveAgent(n) => g.shell.prompt_agent_job(n, true),
            Action::ConfirmRemoveAgent(n, lose) => g.shell.remove_agent(n, lose),
            Action::SettleByAgent(n) => g.shell.settle_by_agent(n),
            Action::SettleByHand(n) => g.shell.settle_by_hand(n),
            Action::FinishMerge(n) => g.shell.end_merge(n, false),
            Action::AbortMerge(n) => g.shell.end_merge(n, true),
            Action::RenameListed(n) => g.shell.prompt_rename_listed(n),
            Action::EndOlder => g.shell.prompt_older(),
            Action::ConfirmEndOlder => g.shell.end_older(),
            Action::NextSession => g.shell.step_session(1),
            Action::PrevSession => g.shell.step_session(-1),
            Action::LastSession => g.shell.last_session(),
            // The session keeps running: closing the window ends nothing of it.
            Action::Detach => el.exit(),
            Action::CheckUpdates => g.shell.check_updates(true),
            Action::Update => g.shell.prompt_update(),
            Action::ConfirmUpdate => g.shell.update_now(),
            Action::OpenRelease => g.shell.open_release(),
            Action::MoveTab => g.shell.prompt_move(),
            Action::MoveTabTo(n) => g.shell.move_tab_listed(n),
            Action::MoveTabNew => {
                if let Some(name) = typed {
                    g.shell.move_tab(&name);
                }
            }
            Action::PaneWindow => {
                if let Some(pane) = g.shell.pane_for_window() {
                    shell::allow_foreground();
                    if let Err(e) = pane_window::start(pane, &self.args) {
                        g.shell.notify(&format!("Could not open a window for the pane: {e}"), true);
                    }
                }
            }
            Action::Machine => g.shell.prompt_machine(),
            Action::OpenMachine => {
                if let Some(name) = typed {
                    g.shell.look_for(&name);
                }
            }
            Action::StartLayout(n) => g.shell.start_layout(n),
            Action::GoWaiting => g.shell.go_waiting(),
            Action::RenameTab => g.shell.prompt_tab_name(None),
            Action::RenameTabNumbered(number) => g.shell.prompt_tab_name(Some(number)),
            Action::ApplyTabName => {
                if let Some(name) = typed {
                    g.shell.apply_tab_name(&name);
                }
            }
            Action::AutoTabName(number) => g.shell.name_tab(number, ""),
            Action::ColorTab(number, color) => g.shell.color_tab(number, color),
            Action::TabMenuPress => g.shell.tab_menu_press(),
            Action::CloseTabMenu => {}
        }
        if g.shell.tabs.is_empty() {
            el.exit();
        }
        g.window.request_redraw();
    }
}

#[cfg(windows)]
fn backdrop_type(backdrop: Backdrop) -> winit::platform::windows::BackdropType {
    use winit::platform::windows::BackdropType;
    match backdrop {
        Backdrop::None => BackdropType::None,
        Backdrop::Mica => BackdropType::MainWindow,
        Backdrop::Acrylic => BackdropType::TransientWindow,
        Backdrop::Tabbed => BackdropType::TabbedWindow,
    }
}

/// Play the system's sound for something that wants attention.
fn beep() {
    #[cfg(windows)]
    {
        #[link(name = "user32")]
        unsafe extern "system" {
            fn MessageBeep(kind: u32) -> i32;
        }
        const MB_ICONASTERISK: u32 = 0x40;
        unsafe { MessageBeep(MB_ICONASTERISK) };
    }
}

/// Change what the system draws behind the window, where it can.
fn set_backdrop(window: &Window, backdrop: Backdrop) {
    #[cfg(windows)]
    winit::platform::windows::WindowExtWindows::set_system_backdrop(window, backdrop_type(backdrop));
    #[cfg(not(windows))]
    let _ = (window, backdrop);
}

impl ApplicationHandler<()> for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.gfx.is_some() {
            return;
        }
        let look = self.config.window.clone();
        let mut attrs = Window::default_attributes().with_title(self.launch.title.as_deref().unwrap_or("Beacon")).with_visible(false).with_decorations(false).with_transparent(true).with_inner_size(winit::dpi::LogicalSize::new(1100.0, 700.0));
        if let Some((x, y)) = self.position {
            attrs = attrs.with_position(winit::dpi::PhysicalPosition::new(x, y));
        }
        #[cfg(windows)]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            // A class of its own, for window managers and scripts to tell
            // Beacon's windows from others, and its two kinds apart.
            attrs = attrs.with_class_name(CLASS_TERMINAL).with_undecorated_shadow(true);
            // The icon embedded in the program by build.rs, for the
            // taskbar and the window switcher.
            use winit::platform::windows::IconExtWindows;
            let icon = |px: u32| winit::window::Icon::from_resource(1, Some(winit::dpi::PhysicalSize::new(px, px))).ok();
            attrs = attrs.with_window_icon(icon(32)).with_taskbar_icon(icon(256));
            // The window is always made able to be see-through, so that
            // opacity and backdrop can change while it is open: per-pixel
            // alpha on Windows needs a window without a redirection
            // bitmap and a DirectComposition swap chain, which only the
            // DX12 backend provides, and both are fixed when it is made.
            attrs = attrs.with_no_redirection_bitmap(true).with_system_backdrop(backdrop_type(look.backdrop));
        }
        #[cfg(target_os = "macos")]
        {
            // The system's close, minimise and zoom buttons, over Beacon's
            // own title bar: see `macos`.
            use winit::platform::macos::WindowAttributesExtMacOS;
            attrs = attrs.with_decorations(true).with_titlebar_transparent(true).with_title_hidden(true).with_fullsize_content_view(true);
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            // The name the desktop knows the program by: that of the entry
            // `cargo xtask install` writes, whose icon the window then gets.
            use winit::platform::wayland::WindowAttributesExtWayland;
            // A launcher may give the window another, to tell it by.
            let name = self.launch.app_id.as_deref().unwrap_or(NAME_TERMINAL);
            attrs = attrs.with_name(name, name);
        }
        let window = Arc::new(el.create_window(attrs).unwrap());
        window.set_ime_allowed(true);
        let caption = caption::install(&window);
        #[cfg(target_os = "macos")]
        macos::place_window_buttons(&window, shell::TITLE_BAR_HEIGHT as f64, look.focus_mode);
        let backend = self.backend;
        let (instance, surface, adapter) = gpu(|| window_instance(backend), Some(&window));
        let surface = surface.expect("a surface on the window");
        let (device, queue) = pollster::block_on(device(&adapter));
        let size = window.inner_size();
        let caps = surface.get_capabilities(&adapter);
        let format = caps.formats.iter().copied().find(|f| f.remove_srgb_suffix() == *f).unwrap_or(caps.formats[0]);
        let roomy = cfg!(windows) && adapter.get_info().backend == wgpu::Backend::Dx12 && caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied);
        let room = surface_size(&window, (size.width.max(1), size.height.max(1)), roomy, (0, 0));
        let mut config = surface.get_default_config(&adapter, room.0, room.1).unwrap();
        config.format = format;
        config.present_mode = wgpu::PresentMode::AutoVsync;
        let mut opacity = look.opacity.clamp(0.0, 1.0);
        if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::PreMultiplied) {
            config.alpha_mode = wgpu::CompositeAlphaMode::PreMultiplied;
        } else {
            if look.translucent() {
                eprintln!("beacon: this graphics backend cannot present a translucent window (offers {:?}); drawing opaque", caps.alpha_modes);
            }
            opacity = 1.0;
        }
        if std::env::var_os("BEACON_DEBUG_GPU").is_some() {
            let info = adapter.get_info();
            eprintln!("gpu: {} ({:?})  format {:?}  alpha modes {:?}  using {:?}", info.name, info.backend, format, caps.alpha_modes, config.alpha_mode);
        }
        surface.configure(&device, &config);

        let mut renderer = Renderer::new(&device, format);
        let shader_problem = load_shader(&self.config, &device, &mut renderer);
        let proxy = self.proxy.clone();
        let mut shell = Shell::new(
            &self.config,
            window.scale_factor() as f32,
            Arc::new(move || {
                let _ = proxy.send_event(());
            }),
        );
        shell.opacity = opacity;
        shell.settings_apart = true;
        shell.hints = self.keymap.hints();
        shell.bindings = self.keymap.bindings();
        shell.config_file = self.config_path().map(|p| p.display().to_string()).unwrap_or_default();
        open_tabs(&mut shell, &self.config, &self.launch);
        // Once a day, unless the settings say not to: is there a newer Beacon?
        shell.check_updates(false);
        for problem in std::mem::take(&mut self.problems).into_iter().chain(shader_problem) {
            eprintln!("beacon: {problem}");
            shell.notify(&problem, true);
        }
        self.gfx = Some(Gfx { window, surface, config, size: (size.width.max(1), size.height.max(1)), roomy, instance, adapter, device, queue, renderer, shell, settings: None, caption });
        // The window was created hidden: draw its first frame, then show
        // it, so it never appears as an empty white rectangle.
        self.draw();
        if let Some(g) = &mut self.gfx {
            g.window.set_visible(true);
            g.window.request_redraw();
            // `--settings <page>` opens the settings with the window.
            if let Some(page) = flag(&self.args, "--settings") {
                g.shell.show_settings(&page);
            }
        }
        self.sync_settings(el);
    }

    /// Beacon ends, however it was asked to. Its windows are hidden first:
    /// what they show is gone as soon as the surfaces are, but the windows
    /// themselves last until the process ends, which can take a good part
    /// of a second. A window manager took such a window for one that is
    /// there, and kept its border around nothing.
    fn exiting(&mut self, _: &ActiveEventLoop) {
        let Some(g) = &self.gfx else { return };
        if let Some(settings) = &g.settings {
            settings.window.set_visible(false);
        }
        g.window.set_visible(false);
    }

    fn new_events(&mut self, _: &ActiveEventLoop, _: winit::event::StartCause) {
        watchdog::busy();
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        use winit::event_loop::ControlFlow;
        watchdog::idle();
        match self.retry {
            Some(at) if Instant::now() >= at => {
                self.retry = None;
                el.set_control_flow(ControlFlow::Wait);
                if let Some(g) = &self.gfx {
                    g.window.request_redraw();
                    if let Some(w) = &g.settings {
                        w.window.request_redraw();
                    }
                }
            }
            Some(at) => el.set_control_flow(ControlFlow::WaitUntil(at)),
            None => el.set_control_flow(ControlFlow::Wait),
        }
    }

    fn user_event(&mut self, el: &ActiveEventLoop, _: ()) {
        if self.reload.swap(false, Ordering::Relaxed) {
            // A change the settings dialog wrote itself is already applied.
            // It stays known as the dialog's until the file says something
            // else: one write can be noticed more than once.
            let now = self.config_path().and_then(|p| std::fs::read_to_string(p).ok());
            if now.is_none() || now != self.own_write {
                self.own_write = None;
                self.reload_config(false);
            }
        }
        let Some(g) = &mut self.gfx else { return };
        if g.shell.pump() {
            g.window.request_redraw();
        }
        // An update is in place: close, and start it.
        if let Some(next) = g.shell.take_restart() {
            self.restart = Some(next);
            el.exit();
            return;
        }
        // Another window asked for the session this one shows.
        if let Some(pipe) = g.shell.take_machine_window() {
            shell::allow_foreground();
            if let Err(e) = pane_window::start_on(&pipe, &self.args) {
                g.shell.notify(&format!("Could not open a window for the machine: {e}"), true);
            }
        }
        if g.shell.take_raise() {
            g.window.set_minimized(false);
            g.window.focus_window();
            g.window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
        }
        // A pane rang its bell, or an agent began waiting for an answer.
        if g.shell.take_ring() {
            use config::Bell;
            let bell = self.config.terminal.bell;
            if matches!(bell, Bell::Sound | Bell::Both) {
                beep();
            }
            if matches!(bell, Bell::Flash | Bell::Both) && !g.shell.window_focused {
                g.window.request_user_attention(Some(winit::window::UserAttentionType::Informational));
            }
        }
        if g.shell.tabs.is_empty() {
            el.exit();
        }
        self.sync_settings(el);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        let Some(g) = &mut self.gfx else { return };
        if g.settings.as_ref().is_some_and(|w| w.window.id() == id) {
            self.settings_event(event);
        } else if g.window.id() == id {
            // What is done to the window may move its tabs and panes.
            if !matches!(event, WindowEvent::RedrawRequested) {
                g.shell.touched();
            }
            self.terminal_event(el, event);
        } else {
            return; // late word from a window that has closed
        }
        self.sync_settings(el);
    }
}

impl App {
    /// An event of the terminal window.
    fn terminal_event(&mut self, el: &ActiveEventLoop, event: WindowEvent) {
        let Some(g) = &mut self.gfx else { return };
        match event {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::ModifiersChanged(m) => {
                self.modifiers = m.state();
                // Holding Ctrl shows the link under the pointer, without a move.
                let was = g.shell.over_link();
                if g.shell.tab_drag.is_some() {
                    g.window.set_cursor(CursorIcon::Grabbing);
                    g.window.request_redraw();
                    return;
                }
                g.shell.mouse(beacon_vt::MouseAction::Motion, None, mod_bits(self.modifiers));
                if was != g.shell.over_link() {
                    g.window.set_cursor(if was { CursorIcon::Default } else { CursorIcon::Pointer });
                    g.window.request_redraw();
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                g.shell.set_scale(scale_factor as f32);
                g.window.request_redraw();
                if let Some(w) = &g.settings {
                    w.window.request_redraw();
                }
            }
            WindowEvent::Resized(size) => {
                if size.width == 0 || size.height == 0 {
                    return;
                }
                g.size = (size.width, size.height);
                let room = surface_size(&g.window, g.size, g.roomy, (g.config.width, g.config.height));
                if room != (g.config.width, g.config.height) {
                    (g.config.width, g.config.height) = room;
                    g.surface.configure(&g.device, &g.config);
                }
                g.shell.maximized = g.window.is_maximized();
                #[cfg(target_os = "macos")]
                macos::place_window_buttons(&g.window, shell::TITLE_BAR_HEIGHT as f64, g.shell.focus_mode);
                // Draw at the new size now, not at the next turn of the
                // loop: until a frame is shown the resized surface is
                // empty, and a see-through window shows that as a flicker.
                self.draw();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let pos = (position.x as f32, position.y as f32);
                let redraw = g.shell.move_pointer(pos);
                let border = border_width(&g.window);
                let dir = if g.window.is_maximized() { None } else { resize_direction(pos, g.size, border) };
                let over_divider = g.shell.divider_hover().map(|d| if d == Dir::Right { CursorIcon::EwResize } else { CursorIcon::NsResize });
                if g.shell.tab_drag.is_some() {
                    g.window.set_cursor(CursorIcon::Grabbing);
                    g.window.request_redraw();
                    return;
                }
                g.shell.mouse(beacon_vt::MouseAction::Motion, None, mod_bits(self.modifiers));
                let over_link = g.shell.over_link().then_some(CursorIcon::Pointer);
                g.window.set_cursor(dir.map(resize_cursor).or(over_divider).or(over_link).unwrap_or(CursorIcon::Default));
                if redraw || over_link.is_some() {
                    g.window.request_redraw();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                g.shell.pointer = None;
                g.window.request_redraw();
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                let Some(pos) = g.shell.pointer else { return };
                let border = border_width(&g.window);
                if !g.window.is_maximized()
                    && let Some(dir) = resize_direction(pos, g.size, border)
                {
                    let _ = g.window.drag_resize_window(dir);
                    return;
                }
                if let Some(action) = g.shell.action_at(pos.0, pos.1) {
                    if let Action::SelectTab(i) = action {
                        g.shell.begin_tab_drag(i, pos);
                    }
                    self.perform(el, action);
                } else {
                    g.shell.mouse(beacon_vt::MouseAction::Press, Some(beacon_vt::MouseButton::Left), mod_bits(self.modifiers));
                    g.window.request_redraw();
                }
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } if g.shell.finish_tab_drag() => {
                g.window.set_cursor(CursorIcon::Default);
                g.window.request_redraw();
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    MouseButton::Left => beacon_vt::MouseButton::Left,
                    MouseButton::Right => beacon_vt::MouseButton::Right,
                    MouseButton::Middle => beacon_vt::MouseButton::Middle,
                    _ => return,
                };
                // A right click on a tab shows its menu; with the menu
                // showing, a click of these buttons puts it away.
                if state == ElementState::Pressed && (button == beacon_vt::MouseButton::Right && g.shell.tab_menu_at_pointer() || g.shell.close_tab_menu()) {
                    g.window.request_redraw();
                    return;
                }
                // A middle click on a tab closes it.
                if state == ElementState::Pressed
                    && button == beacon_vt::MouseButton::Middle
                    && let Some(index) = g.shell.tab_at_pointer()
                {
                    self.perform(el, Action::CloseTab(index));
                    return;
                }
                let action = if state == ElementState::Pressed { beacon_vt::MouseAction::Press } else { beacon_vt::MouseAction::Release };
                let consumed = g.shell.mouse(action, Some(button), mod_bits(self.modifiers));
                // Right click: copy the selection, or paste when there is none.
                if !consumed && button == beacon_vt::MouseButton::Right && state == ElementState::Pressed && g.shell.pointer_in_pane() {
                    if let Some(text) = g.shell.selection_text() {
                        copy_text(&text);
                        g.shell.clear_selection();
                    } else if let Some(text) = clipboard_text() {
                        g.shell.paste(&text);
                    }
                }
                g.window.request_redraw();
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let rows = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y * 3.0,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / g.shell.painter.glyphs.metrics.h,
                };
                g.shell.wheel(rows, mod_bits(self.modifiers));
                g.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Commit(text)) => {
                g.shell.text(&text);
                g.window.request_redraw();
            }
            WindowEvent::Focused(focused) => {
                // The cursor is an outline while the window is in the background.
                g.shell.window_focused = focused;
                if !focused {
                    g.shell.tab_drag = None;
                    g.shell.close_tab_menu();
                    g.shell.release_buttons();
                    self.held.clear(); // their releases go to another window
                }
                g.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Preedit(text, _)) => {
                g.shell.preedit(&text);
                g.window.request_redraw();
            }
            WindowEvent::Ime(Ime::Disabled) => {
                g.shell.preedit("");
                g.window.request_redraw();
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let bound = match event.physical_key {
                    PhysicalKey::Code(code) if event.state == ElementState::Pressed => self.keymap.get(code, self.modifiers),
                    _ => None,
                };
                // Ctrl+C copies when something is selected and is the
                // shell's otherwise, to interrupt what runs in it.
                let bound = match bound {
                    Some(Action::Copy) if self.modifiers == ModifiersState::CONTROL && g.shell.selection_text().is_none() => None,
                    bound => bound,
                };
                // A key puts the menu of a tab away; Escape does only that.
                if event.state == ElementState::Pressed && !matches!(event.logical_key, Key::Named(NamedKey::Control | NamedKey::Shift | NamedKey::Alt | NamedKey::Super)) && g.shell.close_tab_menu() {
                    g.window.request_redraw();
                    if event.logical_key == Key::Named(NamedKey::Escape) {
                        return;
                    }
                }
                if bound == Some(Action::FocusMode) {
                    if !event.repeat {
                        self.perform(el, Action::FocusMode);
                    }
                    return;
                }
                if bound == Some(Action::TogglePalette) {
                    self.perform(el, Action::TogglePalette);
                    return;
                }
                if g.shell.palette.is_some() {
                    // The palette has keyboard focus; nothing reaches the terminal.
                    if event.state != ElementState::Pressed {
                        return;
                    }
                    let key = edit_key(&event.logical_key);
                    let mut action = None;
                    if bound == Some(Action::Paste) || (event.physical_key == PhysicalKey::Code(KeyCode::KeyV) && self.modifiers == ModifiersState::CONTROL) {
                        if let Some(text) = clipboard_text() {
                            g.shell.paste(&text);
                        }
                    } else if matches!(event.logical_key, Key::Named(NamedKey::PageUp | NamedKey::PageDown)) {
                        g.shell.palette_page(event.logical_key == Key::Named(NamedKey::PageDown));
                    } else if let Some(key) = key {
                        action = g.shell.palette_key(key);
                    } else if event.logical_key == Key::Named(NamedKey::F2) {
                        action = g.shell.palette_rename();
                    } else if let Some(text) = typed(&event) {
                        g.shell.text(text);
                    }
                    g.window.request_redraw();
                    if let Some(action) = action {
                        self.perform(el, action);
                    }
                    return;
                }
                if g.shell.reviewing() && bound != Some(Action::Review) {
                    // The view of the agents' changes has the keyboard.
                    if event.state != ElementState::Pressed {
                        return;
                    }
                    let mut action = None;
                    match &event.logical_key {
                        Key::Named(NamedKey::PageUp) => g.shell.review_page(-1),
                        Key::Named(NamedKey::PageDown | NamedKey::Space) => g.shell.review_page(1),
                        key => match edit_key(key) {
                            Some(key) => action = g.shell.review_key(key),
                            None => action = event.text.as_deref().and_then(|t| g.shell.review_letter(t)),
                        },
                    }
                    g.window.request_redraw();
                    if let Some(action) = action {
                        self.perform(el, action);
                    }
                    return;
                }
                if g.shell.finding() && event.state == ElementState::Pressed && bound.is_none_or(|action| action == Action::Paste) {
                    // The search bar has the keyboard; shortcuts still work.
                    if bound.is_some() {
                        if let Some(text) = clipboard_text() {
                            g.shell.paste(&text);
                        }
                    } else if let Some(key) = edit_key(&event.logical_key) {
                        g.shell.find_key(key, self.modifiers.shift_key());
                    } else if let Some(text) = typed(&event) {
                        g.shell.text(text);
                    }
                    g.window.request_redraw();
                    return;
                }
                if g.shell.vi_active() && event.state == ElementState::Pressed {
                    // Its keys go before the shortcuts with the same ones
                    // (Ctrl+V); other shortcuts work, and nothing is typed.
                    if let Some(key) = vi_key(&event, self.modifiers, bound.is_some()) {
                        if let Some(text) = g.shell.vi_key(key) {
                            copy_text(&text);
                        }
                        g.window.request_redraw();
                        return;
                    }
                    if bound.is_none() {
                        return;
                    }
                }
                if let Some(action) = bound {
                    self.perform(el, action);
                    return;
                }
                // The release of a key is the program's only when its press
                // was: not that of a shortcut, nor of a key the palette or
                // the dialog took, which would be a release out of nowhere.
                match event.state {
                    ElementState::Pressed if !self.held.contains(&event.physical_key) => self.held.push(event.physical_key),
                    ElementState::Pressed => {}
                    ElementState::Released => match self.held.iter().position(|key| *key == event.physical_key) {
                        Some(at) => drop(self.held.swap_remove(at)),
                        None => return,
                    },
                }
                if let Some(input) = key_input(&event, self.modifiers)
                    && let Some(session) = g.shell.active_session()
                {
                    session.key(&input);
                }
            }
            WindowEvent::RedrawRequested => self.draw(),
            _ => {}
        }
    }

    /// Have the settings window there while the dialog is open, and gone
    /// when it is not: the dialog is opened and closed in many places.
    fn sync_settings(&mut self, el: &ActiveEventLoop) {
        let Some(g) = &mut self.gfx else { return };
        match (g.shell.settings.is_some(), g.settings.is_some()) {
            (true, false) => match settings_window(el, g) {
                Ok(window) => {
                    g.settings = Some(window);
                    // Made hidden, and shown with its first frame in it.
                    self.draw_settings();
                    if let Some(w) = self.gfx.as_ref().and_then(|g| g.settings.as_ref()) {
                        if std::env::var_os("BEACON_DEBUG_GPU").is_some() {
                            eprintln!("settings window: {}x{}  scale {}  alpha mode {:?}", w.size.0, w.size.1, w.window.scale_factor(), w.config.alpha_mode);
                        }
                        w.window.set_visible(true);
                        w.window.focus_window();
                    }
                }
                Err(e) => {
                    g.shell.close_settings();
                    self.report(&format!("Could not open the settings window: {e}"), true);
                }
            },
            (false, true) => {
                g.settings = None;
                g.window.focus_window();
            }
            _ => {}
        }
    }

    fn draw_settings(&mut self) {
        let Some(g) = &mut self.gfx else { return };
        let Some(w) = &g.settings else { return };
        let Some(frame) = next_frame(&w.surface, &g.device, &w.config, &w.window, &mut self.retry) else { return };
        let view = frame.texture.create_view(&Default::default());
        // The dialog is as large as the screen its own window is on asks.
        g.shell.settings_scale = w.window.scale_factor() as f32;
        g.shell.render_settings(&g.device, &g.queue, &mut g.renderer, &view, w.size);
        caption::update(&w.caption, g.shell.settings_caption(border_width(&w.window)));
        if let Some(r) = g.shell.settings_ime_area() {
            w.window.set_ime_cursor_area(winit::dpi::PhysicalPosition::new(r.x, r.y), winit::dpi::PhysicalSize::new(r.w, r.h));
        }
        w.window.pre_present_notify();
        g.queue.present(frame);
        if g.shell.take_again() {
            w.window.request_redraw();
        }
    }

    /// An event of the settings window. The dialog has the keyboard and
    /// the mouse there; nothing of it reaches a terminal.
    fn settings_event(&mut self, event: WindowEvent) {
        let Some(g) = &mut self.gfx else { return };
        let Some(w) = &mut g.settings else { return };
        let mut edits = Vec::new();
        match event {
            WindowEvent::RedrawRequested => return self.draw_settings(),
            WindowEvent::CloseRequested => g.shell.close_settings(),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::Resized(size) => {
                if size.width == 0 || size.height == 0 {
                    return;
                }
                w.size = (size.width, size.height);
                // As the terminal window's: a roomy surface is not remade
                // as the window is resized, which would blink.
                let room = surface_size(&w.window, w.size, g.roomy, (w.config.width, w.config.height));
                if room != (w.config.width, w.config.height) {
                    (w.config.width, w.config.height) = room;
                    w.surface.configure(&g.device, &w.config);
                }
                return self.draw_settings();
            }
            WindowEvent::CursorMoved { position, .. } => {
                let pos = (position.x as f32, position.y as f32);
                let border = border_width(&w.window);
                let dir = if w.window.is_maximized() { None } else { resize_direction(pos, w.size, border) };
                w.window.set_cursor(dir.map(resize_cursor).unwrap_or(CursorIcon::Default));
                if !g.shell.move_settings_pointer(pos) {
                    return;
                }
                edits = g.shell.settings_drag();
            }
            WindowEvent::CursorLeft { .. } => g.shell.settings_at = None,
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left, .. } => {
                let Some(pos) = g.shell.settings_at else { return };
                let border = border_width(&w.window);
                if !w.window.is_maximized()
                    && let Some(dir) = resize_direction(pos, w.size, border)
                {
                    let _ = w.window.drag_resize_window(dir);
                    return;
                }
                // The band at the top moves the window, as a title bar would.
                // Windows moves it from there itself: see `caption`.
                if g.shell.settings_on_header() {
                    if !cfg!(windows) {
                        let _ = w.window.drag_window();
                    }
                    return;
                }
                edits = g.shell.settings_press();
            }
            WindowEvent::MouseInput { state: ElementState::Released, button: MouseButton::Left, .. } => g.shell.settings_release(),
            WindowEvent::MouseWheel { delta, .. } => g.shell.settings_wheel(match delta {
                MouseScrollDelta::LineDelta(_, y) => y,
                MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
            }),
            WindowEvent::Focused(false) => g.shell.settings_release(),
            WindowEvent::Ime(Ime::Commit(text)) => {
                g.shell.settings_preedit("");
                edits = g.shell.settings_key(None, Default::default(), None, Some(&text));
            }
            WindowEvent::Ime(Ime::Preedit(text, _)) => g.shell.settings_preedit(&text),
            WindowEvent::Ime(Ime::Disabled) => g.shell.settings_preedit(""),
            // The window went to a screen of another scale: draw for it.
            WindowEvent::ScaleFactorChanged { .. } => {}
            WindowEvent::KeyboardInput { event, .. } => {
                if event.state != ElementState::Pressed {
                    return;
                }
                let code = match event.physical_key {
                    PhysicalKey::Code(code) => Some(code),
                    _ => None,
                };
                let bound = code.and_then(|code| self.keymap.get(code, self.modifiers));
                // While a shortcut is being recorded, every key is for it.
                let recording = g.shell.settings_recording();
                let plain_paste = code == Some(KeyCode::KeyV) && self.modifiers == ModifiersState::CONTROL;
                if !recording && (bound == Some(Action::Paste) || plain_paste) {
                    if let Some(text) = clipboard_text() {
                        edits = g.shell.settings_key(None, Default::default(), None, Some(&text.replace(['\r', '\n'], " ")));
                    }
                } else if !recording && bound == Some(Action::ToggleSettings) {
                    g.shell.close_settings();
                } else {
                    edits = g.shell.settings_key(code, self.modifiers, edit_key(&event.logical_key), event.text.as_deref());
                }
            }
            _ => return,
        }
        w.window.request_redraw();
        self.apply_edits(edits);
    }
}

/// The window classes on Windows: what a window manager or a script
/// matches Beacon's windows by, whatever their titles say.
///
/// These two names are a promise: people write rules against them, and
/// a rule stops matching the day a name changes. They are not to be
/// renamed, and a new kind of window gets a new name of its own.
#[cfg(windows)]
const CLASS_TERMINAL: &str = "BeaconTerminal";
#[cfg(windows)]
const CLASS_SETTINGS: &str = "BeaconSettings";


/// The window names on Linux, for the same purpose and with the same
/// promise: each is a window's application id on Wayland, and both the
/// class and the instance of its `WM_CLASS` on X11. The terminal's is
/// also the name of the desktop entry, which is how it gets its icon.
#[cfg(all(unix, not(target_os = "macos")))]
const NAME_TERMINAL: &str = "beacon";
#[cfg(all(unix, not(target_os = "macos")))]
const NAME_SETTINGS: &str = "beacon-settings";

#[cfg(all(test, windows))]
mod class_tests {
    /// Fails when a class is renamed: see the note on the names.
    #[test]
    fn the_window_classes_keep_their_names() {
        assert_eq!((super::CLASS_TERMINAL, super::CLASS_SETTINGS), ("BeaconTerminal", "BeaconSettings"));
    }
}

#[cfg(all(test, unix, not(target_os = "macos")))]
mod name_tests {
    /// Fails when a name is renamed: see the note on the names.
    #[test]
    fn the_window_names_keep_their_names() {
        assert_eq!((super::NAME_TERMINAL, super::NAME_SETTINGS), ("beacon", "beacon-settings"));
    }
}

/// Make the window the settings dialog is shown in, hidden for now. It
/// has no frame of the system's, like the terminal window: the dialog's
/// top band moves it, its edges resize it and its own button closes it.
fn settings_window(el: &ActiveEventLoop, g: &Gfx) -> Result<SettingsWindow, String> {
    #[cfg_attr(target_os = "macos", allow(unused_mut))]
    let mut attrs = Window::default_attributes()
        .with_title("Beacon Settings")
        .with_visible(false)
        .with_decorations(false)
        .with_inner_size(winit::dpi::LogicalSize::new(SETTINGS_SIZE.0, SETTINGS_SIZE.1))
        .with_min_inner_size(winit::dpi::LogicalSize::new(SETTINGS_LEAST.0, SETTINGS_LEAST.1));
    #[cfg(windows)]
    {
        use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
        let icon = |px: u32| winit::window::Icon::from_resource(1, Some(winit::dpi::PhysicalSize::new(px, px))).ok();
        // Made as the terminal window is, since the swap chain is of the
        // same kind: see where that one is made.
        attrs = attrs.with_class_name(CLASS_SETTINGS).with_undecorated_shadow(true).with_no_redirection_bitmap(true).with_window_icon(icon(32)).with_taskbar_icon(icon(256));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // A name of its own, in both places: Wayland gives a window only
        // the first, as its application id. The entry of that name
        // `cargo xtask install` writes, hidden from the menus, gives it
        // the terminal's icon.
        use winit::platform::wayland::WindowAttributesExtWayland;
        attrs = attrs.with_name(NAME_SETTINGS, NAME_SETTINGS);
    }
    let window = Arc::new(el.create_window(attrs).map_err(|e| e.to_string())?);
    window.set_ime_allowed(true);
    let caption = caption::install(&window);
    let surface = g.instance.create_surface(window.clone()).map_err(|e| e.to_string())?;
    let caps = surface.get_capabilities(&g.adapter);
    // One renderer draws both windows, in the format of the first.
    if !caps.formats.contains(&g.config.format) {
        return Err(format!("its surface has no {:?} format", g.config.format));
    }
    let size = window.inner_size();
    let size = (size.width.max(1), size.height.max(1));
    let room = surface_size(&window, size, g.roomy, (0, 0));
    let mut config = surface.get_default_config(&g.adapter, room.0, room.1).ok_or("the graphics adapter cannot draw to it")?;
    config.format = g.config.format;
    config.present_mode = wgpu::PresentMode::AutoVsync;
    // The dialog is solid, whatever the terminal window is.
    if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
        config.alpha_mode = wgpu::CompositeAlphaMode::Opaque;
    }
    surface.configure(&g.device, &config);
    Ok(SettingsWindow { window, surface, config, size, caption })
}

fn flag(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

/// How large to make the surface of a window `size` pixels large, whose
/// surface is `now`. A roomy surface covers the screen the window is on
/// and only ever grows; any other is the window's size.
fn surface_size(window: &Window, size: (u32, u32), roomy: bool, now: (u32, u32)) -> (u32, u32) {
    if !roomy {
        return size;
    }
    let screen = window.current_monitor().map(|m| m.size()).map_or((0, 0), |s| (s.width, s.height));
    (size.0.max(screen.0).max(now.0), size.1.max(screen.1).max(now.1))
}

/// The settings file the command line names: `--config <file>`, or the
/// profile of `--profile <name>`. None for the usual file.
fn explicit_config(args: &[String]) -> Option<PathBuf> {
    flag(args, "--config").map(PathBuf::from).or_else(|| {
        let name = flag(args, "--profile")?;
        Some(profiles::dir_for(&Config::default_path()?).join(format!("{name}.toml")))
    })
}

/// The settings file for `beacon agent` and the like: the one named, or
/// that of the window in whose shell this was started, so that they go
/// by the shell and the agent command of that window.
fn inherited_config(args: &[String]) -> Option<PathBuf> {
    explicit_config(args).or_else(|| std::env::var_os(CONFIG_ENV).filter(|file| !file.is_empty()).map(PathBuf::from))
}

/// Where a window started with settings of its own says which, to what
/// runs in its shells.
const CONFIG_ENV: &str = "BEACON_CONFIG";

/// Settings given on the command line win over the file, also on reload.
fn apply_flags(config: &mut Config, args: &[String]) {
    let get = |name: &str| flag(args, name);
    config.overridden.clear();
    let mut over = |place: &str, flag: &'static str| config.overridden.push((place.to_string(), flag));
    if let Some(cmd) = get("--cmd") {
        over("shell", "--cmd");
        config.shell = cmd;
    }
    if args.iter().any(|a| a == "--vertical-tabs") {
        over("window.vertical-tabs", "--vertical-tabs");
        config.window.vertical_tabs = true;
    }
    if args.iter().any(|a| a == "--no-status-bar") {
        over("window.status-bar", "--no-status-bar");
        config.window.status_bar = false;
    }
    if args.iter().any(|a| a == "--focus-mode") {
        over("window.focus-mode", "--focus-mode");
        config.window.focus_mode = true;
    }
    if let Some(v) = get("--opacity").and_then(|s| s.parse().ok()).filter(|v: &f32| v.is_finite()) {
        over("window.opacity", "--opacity");
        config.window.opacity = v;
    }
    if let Some(v) = get("--tab-opacity").and_then(|s| s.parse().ok()).filter(|v: &f32| v.is_finite()) {
        over("window.tab-opacity", "--tab-opacity");
        config.window.tab_opacity = v;
    }
    if let Some(s) = get("--backdrop") {
        over("window.backdrop", "--backdrop");
        config.window.backdrop = Backdrop::parse(&s).unwrap_or_else(|| panic!("unknown --backdrop {s}"));
    }
    if let Some(s) = get("--shader") {
        over("window.shader", "--shader");
        config.window.shader = s == "on";
    }
    if let Some(s) = get("--persist") {
        over("session.persist", "--persist");
        config.session.persist = s == "on";
    }
    config.session.pipe = get("--pipe");
    // Another machine's shells are kept there and nowhere else.
    if config.session.pipe.as_deref().is_some_and(|pipe| beacon_mux::machine_of(pipe).is_some()) {
        over("session.persist", "--host");
        config.session.persist = true;
    }
    config.session.kept = get("--sessions").map(PathBuf::from);
    // Asking for a session by name asks for sessions.
    if let Some(name) = get("--session") {
        over("session.persist", "--session");
        config.session.persist = true;
        config.session.attach = Some(name);
    }
    config.normalize();
}

/// The files whose changes should reload the settings.
fn watched_files(config: &Config, args: &[String]) -> Vec<PathBuf> {
    Config::path(explicit_config(args).as_deref()).into_iter().chain(config.theme_file()).chain(config.shader_paths()).collect()
}

/// Whether any of `paths` changed since the last call. A path seen for
/// the first time only sets the baseline.
fn files_changed(seen: &mut HashMap<PathBuf, Option<SystemTime>>, paths: &[PathBuf]) -> bool {
    let mut changed = false;
    for path in paths {
        let stamp = std::fs::metadata(path).and_then(|m| m.modified()).ok();
        if let Some(old) = seen.insert(path.clone(), stamp) {
            changed |= old != stamp;
        }
    }
    changed
}

/// An app started from the Finder or the Dock gets the system's bare
/// PATH, not the one the user's login files set up (Homebrew's
/// /opt/homebrew/bin, for one), so the shells and agents Beacon starts
/// would not find what they find in Terminal. Ask the login shell for its
/// PATH and take that. Started from a terminal, Beacon has it already.
#[cfg(target_os = "macos")]
fn take_login_path() {
    use std::io::Read;
    use std::process::{Command, Stdio};
    if std::env::var_os("TERM").is_some() {
        return;
    }
    let shell = std::env::var("SHELL").ok().filter(|s| s.starts_with('/')).unwrap_or_else(|| "/bin/zsh".into());
    // The mark sets the PATH apart from anything the login files print.
    const MARK: &str = "\n=beacon-path=";
    let Ok(mut child) = Command::new(&shell)
        .args(["-l", "-c", &format!("printf '%s%s' '{MARK}' \"$PATH\"")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return;
    };
    let Some(mut out) = child.stdout.take() else { return };
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = out.read_to_string(&mut text);
        let _ = tx.send(text);
    });
    // Login files that hang or wait for input must not hold the window back.
    let Ok(text) = rx.recv_timeout(Duration::from_secs(3)) else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    let _ = (child.wait(), reader.join());
    if let Some((_, path)) = text.rsplit_once(MARK)
        && path.starts_with('/')
        && !path.contains('\n')
    {
        // SAFETY: the first thing main does; the reader thread has ended
        // and no other thread has been started that reads the environment.
        unsafe { std::env::set_var("PATH", path) };
    }
}

fn main() {
    #[cfg(windows)]
    // (The bridge keeps the pipes it was given: started by a cmd, it
    // would get that one's console in their place.)
    if !std::env::args().any(|arg| arg == "--bridge") {
        // SAFETY: a plain system call with no pointers; failing is fine.
        unsafe {
            windows_sys::Win32::System::Console::AttachConsole(windows_sys::Win32::System::Console::ATTACH_PARENT_PROCESS);
        }
    }
    #[cfg(target_os = "macos")]
    take_login_path();
    let (launch, args) = launch::Launch::take(std::env::args().skip(1).collect());
    // Run the Windows installer of an update once the window that
    // downloaded it has closed, then start the new version.
    if args.first().is_some_and(|a| a == "--finish-update") {
        std::process::exit(update::finish(&args));
    }
    // What an earlier update left behind, now that it no longer runs.
    if let Ok(exe) = std::env::current_exe() {
        update::tidy(&exe);
    }
    // The session daemon: owns shells so they outlive windows. Started
    // by a window when needed; it ends when nothing is left to serve.
    // Scripting: `beacon ctl <command>` talks to the session daemon.
    if args.first().is_some_and(|a| a == "ctl") {
        let shell = Config::read(inherited_config(&args).as_deref()).map(|c| c.shell).unwrap_or_else(|_| Config::default().shell);
        std::process::exit(ctl::run(&args[1..], &shell));
    }
    // Start an agent in its own worktree, in a pane of the session daemon.
    if args.first().is_some_and(|a| a == "agent") {
        let config = Config::read(inherited_config(&args).as_deref()).unwrap_or_default();
        std::process::exit(agent::run(&args[1..], &config));
    }
    let args = with_host(args).unwrap_or_else(|e| {
        eprintln!("beacon: {e}");
        std::process::exit(2);
    });
    // A window on another machine reaches this one's sessions through this.
    if args.iter().any(|a| a == "--bridge") {
        let config = Config::read(inherited_config(&args).as_deref()).unwrap_or_default();
        let shell = if config.terminal.shell_integration { integration::integrate(&config.shell) } else { config.shell };
        let pipe = flag(&args, "--pipe").unwrap_or_else(beacon_mux::default_pipe);
        let bridged = std::env::current_exe().and_then(|me| {
            let launch = daemon_of(me, &pipe, flag(&args, "--sessions").map(PathBuf::from));
            shell::bring_earlier(&pipe, &launch);
            beacon_mux::bridge(&pipe, &launch, &shell)
        });
        if let Err(e) = &bridged {
            eprintln!("beacon: {e}");
        }
        std::process::exit(if bridged.is_ok() { 0 } else { 255 });
    }
    // For agents: the same operations as tools, over standard input and output.
    if args.first().is_some_and(|a| a == "mcp") {
        let config = Config::read(inherited_config(&args).as_deref()).unwrap_or_default();
        std::process::exit(mcp::run(&args[1..], &config.shell, &config.agent.command));
    }
    // End every shell the session daemon holds; the daemon then ends too.
    // So do daemons of earlier versions, which hold shells this one cannot show.
    if args.iter().any(|a| a == "--end-sessions") {
        let named = flag(&args, "--pipe");
        let pipe = named.clone().unwrap_or_else(beacon_mux::default_pipe);
        let other = |pipe: &str, which: &str| match beacon_mux::end_daemon(pipe) {
            Ok(()) => println!("ended the session daemon of {which} version, and its shells"),
            Err(e) => eprintln!("beacon: the session daemon of {which} version: {e}"),
        };
        match beacon_mux::Client::connect(&pipe, None, Arc::new(|| {})) {
            Ok(mut client) => {
                for session in client.sessions().unwrap_or_default() {
                    client.end_session(&session.name);
                }
                // Other news comes in between the shells ending.
                let (mut left, deadline) = (client.panes.len(), Instant::now() + Duration::from_secs(5));
                while left > 0 && Instant::now() < deadline {
                    match client.wait(deadline.saturating_duration_since(Instant::now())) {
                        Some(beacon_mux::Event::Exited { .. }) => left -= 1,
                        Some(beacon_mux::Event::Disconnected) | None => break,
                        Some(_) => {}
                    }
                }
                println!("ended {} shell(s)", client.panes.len() - left);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => println!("no session daemon is running"),
            // One that speaks another version cannot be asked: its process is ended.
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported && beacon_mux::machine_of(&pipe).is_none() => other(&pipe, "another"),
            Err(e) => eprintln!("beacon: session daemon: {e}"),
        }
        // Nor do sessions come back that no daemon has taken up yet.
        if named.is_none()
            && !beacon_mux::listening(&pipe)
            && let Some(dir) = kept_dir()
        {
            beacon_mux::forget_kept(&dir);
        }
        if named.is_none() {
            for pipe in beacon_mux::older_daemons() {
                other(&pipe, "an earlier");
            }
        }
        return;
    }
    // Asked by a daemon of whatever version, before it gives its shells away.
    if let Some(format) = flag(&args, "--can-resume") {
        std::process::exit(if format.parse::<u32>().is_ok_and(|format| format <= beacon_mux::HANDOVER_FORMAT) { 0 } else { 1 });
    }
    // Take the shells of the daemon on a pipe into this program, as its own.
    if let Some(from) = flag(&args, "--take-over") {
        let to = flag(&args, "--pipe").unwrap_or_else(beacon_mux::default_pipe);
        let taken = std::env::current_exe().and_then(|me| take_over(&from, me, &to, flag(&args, "--sessions").map(PathBuf::from)));
        if let Err(e) = &taken {
            eprintln!("beacon: the shells were not taken over: {e}");
        }
        std::process::exit(if taken.is_ok() { 0 } else { 1 });
    }
    if args.iter().any(|a| a == "--daemon") {
        let pipe = flag(&args, "--pipe").unwrap_or_else(beacon_mux::default_pipe);
        let kept = flag(&args, "--sessions").map(PathBuf::from);
        let ran = if args.iter().any(|a| a == "--resume") { beacon_mux::daemon::resume(&pipe, kept.as_deref(), &mut std::io::stdin()) } else { beacon_mux::daemon::run_keeping(&pipe, kept.as_deref()) };
        if let Err(e) = ran {
            eprintln!("beacon: session daemon: {e}");
            std::process::exit(1);
        }
        return;
    }
    // A window for one pane is one on the session that pane gets for itself.
    let args = match flag(&args, "--pane") {
        None => args,
        Some(pane) => match pane_window::open(&pane, args) {
            Ok(Some(args)) => args,
            Ok(None) => return, // the window it has came forward
            Err(e) => {
                eprintln!("beacon: {e}");
                std::process::exit(1);
            }
        },
    };
    let get = |name: &str| flag(&args, name);
    // Before any thread is started: what runs in this window's shells
    // finds the settings the window was given.
    if let Some(file) = explicit_config(&args) {
        unsafe { std::env::set_var(CONFIG_ENV, std::fs::canonicalize(&file).unwrap_or(file)) };
    }
    // A window opened from a pane is not in it, and neither is what runs
    // in the window's own shells.
    for name in ["BEACON_PANE", "BEACON_SESSION", ctl::PIPE_ENV] {
        // SAFETY: as above, no thread has been started yet.
        unsafe { std::env::remove_var(name) };
    }
    let pair = |s: String, sep: char| s.split_once(sep).map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap()));
    if args.iter().any(|a| a == "--config-path") {
        match Config::default_path() {
            Some(p) => println!("{}", p.display()),
            None => eprintln!("beacon: no configuration directory on this system"),
        }
        return;
    }
    // The file first, then command-line flags on top of it.
    let mut problems = Vec::new();
    let mut config = Config::read(explicit_config(&args).as_deref()).unwrap_or_else(|e| {
        problems.push(format!("{e}\nUsing the default settings."));
        Config::default()
    });
    apply_flags(&mut config, &args);
    let (keymap, key_problems) = Keymap::new(&config.keys);
    problems.extend(key_problems);
    // An update that was started and did not go through says so now.
    problems.extend(update::take_failure());
    problems.extend(config.problems());
    let backend = get("--backend").map(|s| match s.as_str() {
        "vulkan" => wgpu::Backends::VULKAN,
        "dx12" => wgpu::Backends::DX12,
        other => panic!("unknown --backend {other}"),
    });

    if let Some(path) = get("--snapshot") {
        // A snapshot only uses the session daemon when the command line says so.
        config.session.persist = get("--persist").is_some_and(|s| s == "on");
        for problem in &problems {
            eprintln!("beacon: {problem}");
        }
        snapshot(SnapshotArgs {
            path,
            wait: Duration::from_millis(get("--wait-ms").and_then(|s| s.parse().ok()).unwrap_or(1500)),
            size: get("--size").and_then(|s| s.split_once('x').map(|(w, h)| (w.parse().unwrap(), h.parse().unwrap()))).unwrap_or((1100, 700)),
            tabs: get("--tabs").and_then(|s| s.parse().ok()).unwrap_or(1),
            active: get("--active").and_then(|s| s.parse().ok()),
            hover: get("--hover").and_then(|s| pair(s, ',')),
            feed: get("--feed").map(|p| std::fs::read(p).expect("read --feed file")),
            palette: get("--palette"),
            settings: get("--settings"),
            agents: get("--agents"),
            review: args.iter().any(|a| a == "--review"),
            ask: get("--ask"),
            scale: get("--scale").and_then(|s| s.parse().ok()).unwrap_or(1.0),
            notice: args.iter().any(|a| a == "--notice"),
            problems: problems.clone(),
            scroll: get("--scroll").and_then(|s| s.parse().ok()).unwrap_or(0),
            split: get("--split").unwrap_or_default(),
            select: get("--select").and_then(|s| {
                let v: Vec<u16> = s.split(',').filter_map(|n| n.parse().ok()).collect();
                <[u16; 4]>::try_from(v).ok()
            }),
            config,
            launch,
        });
        return;
    }

    let event_loop = EventLoop::<()>::with_user_event().build().unwrap();
    // Watch the settings and shader files; edits apply while running.
    let watched = Arc::new(Mutex::new(watched_files(&config, &args)));
    let reload = Arc::new(AtomicBool::new(false));
    {
        let (watched, reload, proxy) = (watched.clone(), reload.clone(), event_loop.create_proxy());
        std::thread::spawn(move || {
            let mut seen = HashMap::new();
            loop {
                let paths = watched.lock().unwrap().clone();
                if files_changed(&mut seen, &paths) {
                    reload.store(true, Ordering::Relaxed);
                    if proxy.send_event(()).is_err() {
                        break; // the window is gone
                    }
                }
                std::thread::sleep(Duration::from_millis(400));
            }
        });
    }
    let mut app = App { retry: None, own_write: None, effects: None, told: problems.clone(), held: Vec::new(), args: args.clone(), launch, watched, reload, problems, proxy: event_loop.create_proxy(), config, keymap, backend, position: get("--pos").and_then(|s| s.split_once(',').map(|(x, y)| (x.parse().unwrap(), y.parse().unwrap()))), gfx: None, modifiers: ModifiersState::empty(), last_title_click: None, started: Instant::now(), restart: None };
    watchdog::start();
    event_loop.run_app(&mut app).unwrap();
    // After an update, the new version takes over once this one has let
    // go of its window and its session.
    let restart = app.restart.take();
    drop(app);
    match restart {
        Some(update::Next::Restart(exe)) => {
            if let Err(e) = std::process::Command::new(&exe).args(&args).spawn() {
                eprintln!("beacon: could not start {}: {e}", exe.display());
            }
        }
        Some(update::Next::Helper(mut helper)) => {
            if let Err(e) = helper.spawn() {
                eprintln!("beacon: could not start the update: {e}");
            }
        }
        None => {}
    }
}

#[cfg(test)]
mod reload_tests {
    use super::*;

    #[test]
    fn a_machine_is_a_pipe_of_its_own_and_keeps_its_shells() {
        let args = |all: &[&str]| all.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let named = with_host(args(&["--host", "me@box", "--persist", "off"])).unwrap();
        assert_eq!(named, args(&["--pipe", "ssh:me@box", "--persist", "off"]));
        assert!(with_host(args(&["--host"])).is_err() && with_host(args(&["--host", "-x"])).is_err());
        let mut config = Config::default();
        apply_flags(&mut config, &named);
        assert_eq!((config.session.pipe.as_deref(), config.session.persist), (Some("ssh:me@box"), true));
    }

    #[test]
    fn flags_win_over_the_file_and_are_remembered() {
        let args: Vec<String> = ["beacon", "--opacity", "0.5", "--session", "work"].iter().map(|s| s.to_string()).collect();
        let mut config = Config::default();
        apply_flags(&mut config, &args);
        assert_eq!((config.window.opacity, config.session.persist, config.session.attach.as_deref()), (0.5, true, Some("work")));
        assert_eq!(config.overridden, [("window.opacity".to_string(), "--opacity"), ("session.persist".to_string(), "--session")]);
        // Again, as on a reload: not listed twice.
        apply_flags(&mut config, &args);
        assert_eq!(config.overridden.len(), 2);
        apply_flags(&mut config, &["beacon".to_string()]);
        assert!(config.overridden.is_empty());
    }

    #[test]
    fn a_file_counts_as_changed_only_after_it_was_first_seen() {
        let path = std::env::temp_dir().join(format!("beacon-watch-{}.toml", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let paths = vec![path.clone()];
        let mut seen = HashMap::new();
        assert!(!files_changed(&mut seen, &paths), "first look sets the baseline");
        assert!(!files_changed(&mut seen, &paths), "still missing");
        std::fs::write(&path, "a").unwrap();
        assert!(files_changed(&mut seen, &paths), "created");
        assert!(!files_changed(&mut seen, &paths), "untouched");
        std::fs::remove_file(&path).unwrap();
        assert!(files_changed(&mut seen, &paths), "deleted");
    }
}
