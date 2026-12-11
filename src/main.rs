//! VibeCAD: a small native window over FreeCAD's modelling core.
//!
//! FreeCAD runs headless in its own process (see `worker/vibecad_worker.py`); this program draws
//! its shapes with wgpu and edits its documents through that worker.
//!
//!     vibecad [document.FCStd | project.vibecad]
//!     vibecad --mcp        an MCP server on stdio that drives the running window (see agent.rs)
//!     vibecad --scan-cache <file>
//!                          read a scan into its cache (or find it there) and print where the
//!                          cache is, as one line of JSON: FreeCAD's VibeCAD addon draws scans
//!                          from it

// The MCP tools' input schemas are one large `json!` literal (see mcp.rs).
#![recursion_limit = "512"]

mod agent;
mod app;
mod attached;
mod camera;
mod cloud;
mod mcp;
mod modelling;
mod navigation;
mod picking;
mod minirender;
mod profile;
mod recent;
mod project;
mod project_add;
mod render;
mod scene;
mod selftest;
mod sketcher;
mod ui_chrome;
mod update;
mod worker;

fn main() -> eframe::Result {
    if std::env::args_os().nth(1).is_some_and(|a| a == "--scan-cache") {
        std::process::exit(scan_cache(std::env::args_os().nth(2)));
    }
    if std::env::args_os().nth(1).is_some_and(|a| a == "--mcp") {
        if let Err(e) = mcp::serve() {
            eprintln!("vibecad --mcp: {e:#}");
            std::process::exit(1);
        }
        return Ok(());
    }
    // `vibecad --attach`: only the 3D view, of the document open in the FreeCAD that started it
    // (see `Worker::attach`), drawn for a tab of FreeCAD's window (see `attached`).
    let attach = std::env::args_os().nth(1).is_some_and(|a| a == "--attach");
    let open = if attach { None } else { std::env::args_os().nth(1).map(std::path::PathBuf::from) };
    // The self-test starts from the defaults and leaves the user's settings alone; a view in
    // FreeCAD reads them and keeps nothing (the window's size is FreeCAD's tab's).
    let (profile, settings, problem) = if std::env::var_os("VIBECAD_SELFTEST").is_some() {
        (profile::Profile::off(), Default::default(), None)
    } else if attach {
        let (_, settings, _) = profile::Profile::load();
        (profile::Profile::off(), settings, None)
    } else {
        profile::Profile::load()
    };
    // Ask the GPU for the buffer sizes it really has: wgpu's defaults stop at 256 MB, which a
    // large assembly passes.
    let mut wgpu_options = eframe::egui_wgpu::WgpuConfiguration::default();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup {
        let base = setup.device_descriptor.clone();
        setup.device_descriptor = std::sync::Arc::new(move |adapter| {
            let mut d = base(adapter);
            let have = adapter.limits();
            d.required_limits.max_buffer_size = have.max_buffer_size;
            // Face colours live in a storage buffer, one per face of every instance.
            d.required_limits.max_storage_buffer_binding_size = have.max_storage_buffer_binding_size;
            d
        });
    }
    if attach {
        // Nobody sees the window: waiting for its display would only slow the frames FreeCAD gets.
        wgpu_options.surface.present_mode = eframe::wgpu::PresentMode::AutoNoVsync;
    }
    let options = eframe::NativeOptions {
        renderer: eframe::Renderer::Wgpu,
        wgpu_options,
        viewport: if attach {
            // FreeCAD shows the window's frames in its tab: the window itself waits off the
            // screen, with no frame and no taskbar button.
            eframe::egui::ViewportBuilder::default()
                .with_inner_size([800.0, 600.0])
                .with_position(attached::OFF_SCREEN)
                .with_decorations(false)
                .with_taskbar(false)
                .with_title("VibeCAD view")
        } else {
            eframe::egui::ViewportBuilder::default()
                .with_inner_size(settings.window_size)
                .with_maximized(settings.maximized)
                .with_title("VibeCAD")
        },
        ..Default::default()
    };
    eframe::run_native("VibeCAD", options, Box::new(move |cc| {
        if attach {
            return app::App::attached(cc, profile, settings).map(|a| Box::new(a) as Box<dyn eframe::App>).map_err(|e| e.into());
        }
        Ok(Box::new(app::App::new(cc, open, profile, settings, problem)))
    }))
}

/// `vibecad --scan-cache <file>`: the scan's cache, built when there is none for the file as it
/// is now. One line of JSON on stdout, `{"cache", "points", "triangles", "fingerprint",
/// "from_cache", "ms"}` (the fingerprint is the one a mask of deleted points carries, in hex),
/// or `{"error"}` and exit code 1.
fn scan_cache(file: Option<std::ffi::OsString>) -> i32 {
    let started = std::time::Instant::now();
    let made = (|| -> anyhow::Result<serde_json::Value> {
        let path = std::path::PathBuf::from(file.ok_or_else(|| anyhow::anyhow!("usage: vibecad --scan-cache <file>"))?);
        let dir = cloud::cache_dir().ok_or_else(|| anyhow::anyhow!("no folder for the scan cache (LOCALAPPDATA is not set)"))?;
        let c = cloud::load(&path, Some(&dir), &cloud::Progress::default())?;
        let cache = cloud::cache_file(&path, &dir)?;
        if !cache.is_file() {
            anyhow::bail!("the scan was read but its cache could not be written in {}", dir.display());
        }
        Ok(serde_json::json!({
            "cache": cache.to_string_lossy(),
            "points": c.points.len(),
            "triangles": c.triangles.len(),
            "fingerprint": format!("{:016x}", c.fingerprint()),
            "from_cache": c.from_cache,
            "ms": (started.elapsed().as_secs_f64() * 1e3).round(),
        }))
    })();
    match made {
        Ok(v) => {
            println!("{v}");
            0
        }
        Err(e) => {
            println!("{}", serde_json::json!({ "error": format!("{e:#}") }));
            1
        }
    }
}
