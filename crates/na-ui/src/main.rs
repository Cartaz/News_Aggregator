//! News Aggregator — Native Rust Dark Neumorphism desktop application.
//!
//! Uses `iced::daemon` drawn by `wgpu` (Vulkan, or OpenGL when Vulkan finds no GPU) on
//! Wayland/X11 and bounded thread pools (`TOKIO_WORKER_THREADS=2`, `MALLOC_ARENA_MAX=2`)
//! for frames under 8.334 ms (120 Hz) and a small memory footprint.

mod app;
mod icons;
mod widgets;

use std::cell::RefCell;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode};
use std::time::Instant;

use app::{AppFlags, NewsApp};
use jiff::Timestamp;
use na_core::feed_parser::parse_feed_bytes;
use na_core::feed_serializer::{deserialize_catalog_str, serialize_catalog};
use na_core::models::FeedSource;
use na_infra::paths::AppPaths;
use na_infra::single_instance::{self, InstanceClaim};
use suite_ui::ThemeTokens;

fn run_core_benchmark() {
    let now = Timestamp::now();
    let sample_items: String = (0..50)
        .map(|i| {
            format!(
                "<item><title>Articolo {i} su &lt;b&gt;Rust&lt;/b&gt; e Wayland</title>\
                 <link>https://example.com/news/{i}?utm_source=rss&amp;id={i}#top</link>\
                 <guid>urn:bench:{i}</guid>\
                 <description>&lt;p&gt;Sommario dettagliato con &lt;a href='x'&gt;HTML&lt;/a&gt; {i}.&lt;/p&gt;</description>\
                 <pubDate>Sat, 28 Nov 2026 12:00:00 +0000</pubDate></item>"
            )
        })
        .collect();
    let rss = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><rss version=\"2.0\"><channel><title>Bench Feed</title>{sample_items}</channel></rss>"
    )
    .into_bytes();

    let iterations = 1000usize;
    let t0 = Instant::now();
    let mut last_count = 0usize;
    let mut last_json_bytes = 0usize;
    for _ in 0..iterations {
        let mut src = FeedSource::new("https://example.com/feed.xml", "Bench");
        let (_, items) = parse_feed_bytes(&rss, &src.id(), &src.url, now).expect("valid bench rss");
        src.replace_items(items, now);
        let encoded = serialize_catalog(std::iter::once(&src)).expect("serialize bench");
        let (decoded, _) = deserialize_catalog_str(&encoded);
        last_count = decoded[0].items.len();
        last_json_bytes = encoded.len();
    }
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!(
        "RUST_CORE_PIPELINE_AVG_MS={:.4} (items={}, json_bytes={})",
        elapsed_ms / (iterations as f64),
        last_count,
        last_json_bytes
    );
}

/// Set when the app starts itself again with OpenGL.
const OPENGL_RESTART: &str = "NEWS_AGGREGATOR_OPENGL";

fn main() -> ExitCode {
    // Unless told otherwise, wgpu starts OpenGL next to Vulkan, and OpenGL keeps Mesa's LLVM
    // and gallium loaded (about 18 MiB) for as long as the app runs, even in the tray.
    // Without a GPU Vulkan driver the app starts again with OpenGL: Mesa's CPU Vulkan driver
    // (lavapipe) must not win over a GPU that only OpenGL can use.
    let opengl_restart = std::env::var_os(OPENGL_RESTART).is_some();
    let vulkan_first = !opengl_restart && std::env::var_os("WGPU_BACKEND").is_none();
    let gpu_defaults: &[(&'static str, &str)] = if opengl_restart {
        // OpenGL, or as a last resort a CPU Vulkan driver.
        &[("WGPU_BACKEND", "gl,vulkan")]
    } else if vulkan_first {
        &[
            ("WGPU_BACKEND", "vulkan"),
            ("VK_LOADER_DRIVERS_DISABLE", "*lvp_icd*"),
        ]
    } else {
        &[]
    };
    // Bound worker thread pools too. Programs the app opens do not inherit these defaults.
    let defaults = [("TOKIO_WORKER_THREADS", "2"), ("MALLOC_ARENA_MAX", "2")];
    let mut own_env = Vec::new();
    // SAFETY: invoked at the very beginning of `main()` before spawning any threads.
    unsafe {
        std::env::remove_var(OPENGL_RESTART);
        for &(name, value) in gpu_defaults.iter().chain(&defaults) {
            if std::env::var_os(name).is_none() {
                std::env::set_var(name, value);
                own_env.push(name);
            }
        }
    }
    na_infra::desktop::set_app_only_env(own_env.clone());

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--bench-core") {
        run_core_benchmark();
        return ExitCode::SUCCESS;
    }

    let flags = AppFlags {
        autostart: !args.iter().any(|a| a == "--no-autostart"),
        enable_tray: !args.iter().any(|a| a == "--no-tray"),
        start_hidden: args.iter().any(|a| a == "--start-hidden"),
    };

    let paths = AppPaths::from_xdg();
    if let Err(err) = paths.ensure_user_dirs() {
        eprintln!("Impossibile preparare le cartelle dell'applicazione: {err}");
    }
    na_infra::diagnostics::init_logging(paths.log_file.clone());
    let instance = match single_instance::claim(&paths.data_dir) {
        InstanceClaim::Primary(guard) => guard,
        InstanceClaim::AlreadyRunning => {
            eprintln!("News Aggregator è già in esecuzione.");
            if !flags.start_hidden
                && let Err(err) = single_instance::request_show(&paths.data_dir)
            {
                eprintln!("Impossibile mostrare la finestra già aperta: {err}");
            }
            return ExitCode::SUCCESS;
        }
    };
    // iced asks for a function it could call again, but starts the application once.
    let start = RefCell::new(Some((flags, paths, instance)));
    let boot = move || {
        let (flags, paths, instance) = start.take().expect("the application starts once");
        NewsApp::new(flags, paths, instance)
    };
    let outcome = iced::daemon(boot, NewsApp::update, NewsApp::view)
        .title(NewsApp::title)
        .subscription(NewsApp::subscription)
        .theme(NewsApp::theme)
        .default_font(iced::Font::with_name(ThemeTokens::FONT_NAME))
        .settings(iced::Settings {
            default_text_size: iced::Pixels(13.0),
            default_font: iced::Font::with_name(ThemeTokens::FONT_NAME),
            ..Default::default()
        })
        .run();
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(iced::Error::GraphicsCreationFailed(err)) if vulkan_first => {
            eprintln!("Vulkan non disponibile ({err}): riavvio con OpenGL.");
            // The window was being opened, so the new process must show it. `/proc/self/exe`
            // still works if the binary was replaced since the start.
            let mut restart = Command::new("/proc/self/exe");
            restart
                .arg0(args.first().map_or("news-aggregator", String::as_str))
                .args(args.iter().skip(1).filter(|a| *a != "--start-hidden"))
                .env(OPENGL_RESTART, "1");
            for name in own_env {
                restart.env_remove(name);
            }
            let err = restart.exec();
            eprintln!("Interfaccia non avviata: {err}");
            ExitCode::FAILURE
        }
        Err(err) => {
            eprintln!("Interfaccia non avviata: {err}");
            ExitCode::FAILURE
        }
    }
}
