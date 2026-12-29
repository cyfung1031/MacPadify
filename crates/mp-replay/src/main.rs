//! macpadify-replay — docs/TESTING.md.
//!
//! ```text
//! macpadify-replay info   <file.mprec>                      header + report statistics
//! macpadify-replay run    <file.mprec> [--settings s.toml] [--mode agent|raw] [--dpi n] [--app x.exe]
//!                                                           print GestureEvents and OutputCommands
//! macpadify-replay record <file.mprec> [--note text] [--seconds n]
//!                                                           (Windows) capture raw reports
//! ```
//!
//! The command line is parsed in `cli`; the settings file is only read, never rewritten.

use std::path::Path;

use mp_config::Settings;
use mp_core::record::RecordReader;
use mp_replay::cli::{self, Command};
use mp_replay::{replay_commands, Mode, Options};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match cli::parse(&args) {
        Err(e) => {
            eprintln!("{e}\n\n{}", cli::USAGE);
            std::process::exit(2);
        }
        Ok(Command::Help) => {
            println!("{}", cli::USAGE);
            Ok(())
        }
        Ok(Command::Info(file)) => info(&file),
        Ok(Command::Run {
            file,
            settings,
            options,
        }) => run(&file, settings.as_deref(), &options),
        Ok(Command::Record {
            file,
            note,
            seconds,
        }) => record::record(&file, &note, seconds),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

mod record {
    //! `record`: raw reports from the first Precision Touchpad Raw Input reports, for a fixed time.

    use std::path::Path;

    #[cfg(not(windows))]
    pub fn record(_path: &Path, _note: &str, _seconds: u64) -> Result<(), String> {
        Err("record needs Windows (Raw Input from a Precision Touchpad)".into())
    }

    #[cfg(windows)]
    pub fn record(path: &Path, note: &str, seconds: u64) -> Result<(), String> {
        use std::io::Write;
        use std::time::{Duration, Instant};

        use mp_core::record::{encode_header, RecordHeader, FORMAT_VERSION};
        use mp_platform::{InputEvent, InputSource};
        use mp_replay::capture::{capture, Source};

        let (tx, events) = crossbeam_channel::bounded(4096);
        // Every return below drops `source`, which lets go of the queue before it stops the
        // input thread.
        let source = Source {
            handle: Box::new(mp_platform::windows::rawinput::RawInputSource::new())
                .start(tx)
                .map_err(|e| e.to_string())?,
            events,
        };
        let wait_device = Instant::now() + Duration::from_secs(5);
        let device = loop {
            match source.events.recv_deadline(wait_device) {
                Ok(InputEvent::DeviceAdded(d)) => break d,
                Ok(_) if Instant::now() < wait_device => continue,
                _ => return Err("no Precision Touchpad found".into()),
            }
        };
        let created = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        // Encoded before the file exists: a note that is too long leaves nothing behind.
        let header = encode_header(&RecordHeader {
            mprec: FORMAT_VERSION,
            device: device.clone(),
            created: mp_core::record::utc_timestamp(created),
            note: note.to_owned(),
        })
        .map_err(|e| e.to_string())?;
        let shown = path.display();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| format!("{shown}: {e}"))?;
        let mut out = std::io::BufWriter::new(file);
        println!(
            "recording {} for {seconds} s: do the gesture now",
            device.display_name
        );
        let end = Instant::now() + Duration::from_secs(seconds);
        let got = out
            .write_all(&header)
            .map_err(|e| e.to_string())
            .and_then(|()| capture(&source.events, device.id, end, &mut out))
            .map_err(|e| format!("{shown}: {e}; the recording is incomplete"))?;
        if got.cut_short {
            return Err(format!(
                "{shown}: the touchpad went away after {} reports; the recording is incomplete",
                got.reports
            ));
        }
        println!("saved {} reports to {shown}", got.reports);
        Ok(())
    }
}

type Reader = RecordReader<std::io::BufReader<std::fs::File>>;

/// Opens a recording for streaming: reports are read one at a time, never all held in memory.
fn open(path: &Path) -> Result<Reader, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    RecordReader::new(std::io::BufReader::new(file)).map_err(|e| e.to_string())
}

fn info(path: &Path) -> Result<(), String> {
    let mut reader = open(path)?;
    let h = reader.header().clone();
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
    let (mut count, mut hybrid) = (0usize, 0usize);
    let (mut first, mut last) = (None, None);
    while let Some(r) = reader.next_report().map_err(|e| e.to_string())? {
        count += 1;
        hybrid += usize::from(r.contact_count == Some(0));
        first.get_or_insert(r.t);
        last = Some(r.t);
    }
    println!("reports  : {count}");
    if let (Some(a), Some(b)) = (first, last) {
        println!("duration : {:.1} ms", b.saturating_sub(a).as_ms_f32());
    }
    println!("hybrid continuation reports: {hybrid}");
    Ok(())
}

/// Replays the recording offline and prints each gesture event with the commands it maps to,
/// after a line with everything that was assumed.
fn run(path: &Path, settings: Option<&Path>, options: &Options) -> Result<(), String> {
    let reader = open(path)?;
    let device = reader.header().device.clone();
    let (settings, warnings) = match settings {
        Some(p) => mp_config::read_settings(p)?,
        None => (Settings::default(), Vec::new()),
    };
    for w in &warnings {
        println!("# settings: {} {}", w.key, w.message_id);
    }
    let overrides = settings.devices.get(&device.key);
    println!(
        "# mode {}, {} DPI, foreground {}, touchpad overrides {}",
        match options.mode {
            Mode::Agent => "agent",
            Mode::Raw => "raw (switched-off gestures are shown)",
        },
        options.dpi,
        options.app.as_deref().unwrap_or("unknown (no app rule)"),
        if overrides.is_some() { "yes" } else { "none" },
    );
    if options.mode == Mode::Agent
        && !(settings.general.enabled && overrides.is_none_or(|o| o.enabled))
    {
        println!("# switched off in the settings: the agent does nothing (see --mode raw)");
    }
    for (ev, mapped) in replay_commands(device, settings, options, reader)? {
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
