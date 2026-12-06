//! macpadify-replay — docs/TESTING.md.
//!
//! ```text
//! macpadify-replay info   <file.mprec>                      header + report statistics
//! macpadify-replay run    <file.mprec> [--settings s.toml]  print GestureEvents and OutputCommands
//! macpadify-replay record <file.mprec> [--note text]        (Windows) capture raw reports
//! ```

use std::path::Path;
use std::sync::Arc;

use mp_actions::{ActionMapper, MapContext};
use mp_config::Settings;
use mp_core::{FrameAssembler, Micros};
use mp_engine::{Engine, EngineConfig};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("info") => args
            .get(1)
            .ok_or("missing file".to_string())
            .and_then(|f| info(Path::new(f))),
        Some("run") => args
            .get(1)
            .ok_or("missing file".to_string())
            .and_then(|f| run(Path::new(f), settings_arg(&args))),
        Some("record") => Err(
            "[P2] record: needs the Windows raw input source (mp-platform::windows::rawinput)"
                .into(),
        ),
        _ => Err("usage: macpadify-replay info|run|record <file.mprec> [--settings s.toml]".into()),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn settings_arg(args: &[String]) -> Option<&str> {
    args.iter()
        .position(|a| a == "--settings")
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

fn load(path: &Path) -> Result<mp_core::record::Recording, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    mp_core::record::read(std::io::BufReader::new(file)).map_err(|e| e.to_string())
}

fn info(path: &Path) -> Result<(), String> {
    let rec = load(path)?;
    let h = &rec.header;
    println!(
        "device   : {} ({:04x}:{:04x}) {:.1}×{:.1} mm{}",
        h.device.display_name,
        h.device.vendor_id,
        h.device.product_id,
        h.device.x.extent_mm,
        h.device.y.extent_mm,
        if h.device.size_is_guess {
            " (guessed)"
        } else {
            ""
        }
    );
    println!("created  : {}", h.created);
    println!("note     : {}", h.note);
    println!("reports  : {}", rec.reports.len());
    if let (Some(a), Some(b)) = (rec.reports.first(), rec.reports.last()) {
        println!("duration : {:.1} ms", b.t.saturating_sub(a.t).as_ms_f32());
    }
    let hybrid = rec
        .reports
        .iter()
        .filter(|r| r.contact_count == Some(0))
        .count();
    println!("hybrid continuation reports: {hybrid}");
    Ok(())
}

/// Same pipeline as the agent's engine thread, single device, offline.
fn run(path: &Path, settings: Option<&str>) -> Result<(), String> {
    let rec = load(path)?;
    let settings: Settings = match settings {
        Some(p) => toml::from_str(&std::fs::read_to_string(p).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?,
        None => Settings::default(),
    };
    let cfg = EngineConfig::compile(&settings, &rec.header.device);
    let mut assembler = FrameAssembler::new(rec.header.device.clone(), cfg.settle);
    let mut engine = Engine::new(cfg);
    let mut mapper = ActionMapper::new(Arc::new(settings));
    let ctx = MapContext {
        dpi: 96.0,
        ..Default::default()
    };

    let mut frames = Vec::new();
    let mut events = Vec::new();
    let mut last_t = Micros::ZERO;
    for report in &rec.reports {
        // Fire deadlines that passed between reports, exactly like the engine thread.
        while let Some(d) = engine.next_deadline().filter(|d| *d <= report.t) {
            engine.on_tick(d, &mut events);
        }
        frames.clear();
        assembler.push(report, &mut frames);
        for f in &frames {
            engine.on_frame(f, &mut events);
        }
        last_t = report.t;
    }
    let mut guard = 0;
    while let Some(d) = engine.next_deadline() {
        engine.on_tick(d.max(last_t), &mut events);
        guard += 1;
        if guard > 10_000 {
            return Err("engine kept scheduling deadlines".into());
        }
    }
    for ev in &events {
        let mapped = mapper.map(ev, &ctx);
        println!(
            "{:>8.1} ms  {:?} {:?}  →  {:?}",
            ev.t.as_ms_f32(),
            ev.phase,
            ev.kind,
            mapped.commands
        );
    }
    Ok(())
}
