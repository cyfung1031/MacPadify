//! macpadify-replay — docs/TESTING.md.
//!
//! ```text
//! macpadify-replay info   <file.mprec>                      header + report statistics
//! macpadify-replay run    <file.mprec> [--settings s.toml]  print GestureEvents and OutputCommands
//! macpadify-replay record <file.mprec> [--note text] [--seconds n]
//!                                                           (Windows) capture raw reports
//! ```

use std::path::Path;
use std::sync::Arc;

use mp_actions::{ActionMapper, MapContext};
use mp_config::Settings;
use mp_core::record::RecordReader;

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
        Some("record") => args.get(1).ok_or("missing file".to_string()).and_then(|f| {
            let seconds = record_seconds(&args)?;
            record::record(Path::new(f), option(&args, "--note").unwrap_or(""), seconds)
        }),
        _ => Err(
            "usage: macpadify-replay info|run <file.mprec> [--settings s.toml]\n       \
                  macpadify-replay record <file.mprec> [--note text] [--seconds n]"
                .into(),
        ),
    };
    if let Err(e) = result {
        eprintln!("{e}");
        std::process::exit(1);
    }
}

fn settings_arg(args: &[String]) -> Option<&str> {
    option(args, "--settings")
}

/// The value after `name`, if given.
fn option<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// Default and longest recording, in seconds.
const RECORD_DEFAULT_SECONDS: u64 = 20;
const RECORD_MAX_SECONDS: u64 = 300;

/// `--seconds n`: 1‥300, default 20.
fn record_seconds(args: &[String]) -> Result<u64, String> {
    match option(args, "--seconds") {
        None => Ok(RECORD_DEFAULT_SECONDS),
        Some(v) => match v.parse::<u64>() {
            Ok(n) if (1..=RECORD_MAX_SECONDS).contains(&n) => Ok(n),
            _ => Err(format!(
                "--seconds takes 1 to {RECORD_MAX_SECONDS}, not {v:?}"
            )),
        },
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

        use mp_core::record::{write_header, write_report, RecordHeader, FORMAT_VERSION};
        use mp_platform::{InputEvent, InputSource};

        let (tx, rx) = crossbeam_channel::bounded(4096);
        let handle = Box::new(mp_platform::windows::rawinput::RawInputSource::new())
            .start(tx)
            .map_err(|e| e.to_string())?;
        let wait_device = Instant::now() + Duration::from_secs(5);
        let device = loop {
            let left = wait_device.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(InputEvent::DeviceAdded(d)) => break d,
                Ok(_) => continue,
                Err(_) => return Err("no Precision Touchpad found".into()),
            }
        };
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let mut out = std::io::BufWriter::new(file);
        let created = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let header = RecordHeader {
            mprec: FORMAT_VERSION,
            device: device.clone(),
            created: mp_core::record::utc_timestamp(created),
            note: note.to_owned(),
        };
        write_header(&mut out, &header).map_err(|e| e.to_string())?;
        println!(
            "recording {} for {seconds} s: do the gesture now",
            device.display_name
        );
        let end = Instant::now() + Duration::from_secs(seconds);
        let mut n = 0u64;
        while let Ok(ev) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            if let InputEvent::Report(r) = ev {
                if r.device == device.id {
                    write_report(&mut out, &r).map_err(|e| e.to_string())?;
                    n += 1;
                }
            }
        }
        drop(handle);
        out.flush()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        println!("saved {n} reports to {}", path.display());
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

/// Replays the recording offline and prints each gesture event with the commands it maps to.
fn run(path: &Path, settings: Option<&str>) -> Result<(), String> {
    let reader = open(path)?;
    let device = reader.header().device.clone();
    let settings: Settings = match settings {
        Some(p) => {
            mp_config::disk::from_str(&std::fs::read_to_string(p).map_err(|e| e.to_string())?)?
        }
        None => Settings::default(),
    };
    let events = mp_replay::replay(device, &settings, reader)?;
    let mut mapper = ActionMapper::new(Arc::new(settings));
    let ctx = MapContext {
        dpi: 96.0,
        ..Default::default()
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn record_seconds_defaults_and_bounds() {
        assert_eq!(record_seconds(&args(&["record", "f"])), Ok(20));
        assert_eq!(
            record_seconds(&args(&["record", "f", "--seconds", "60"])),
            Ok(60)
        );
        assert!(record_seconds(&args(&["record", "f", "--seconds", "0"])).is_err());
        assert!(record_seconds(&args(&["record", "f", "--seconds", "301"])).is_err());
        assert!(record_seconds(&args(&["record", "f", "--seconds", "x"])).is_err());
        assert_eq!(
            option(&args(&["record", "f", "--note", "drag"]), "--note"),
            Some("drag")
        );
    }
}
