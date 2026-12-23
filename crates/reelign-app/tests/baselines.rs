//! Optional external comparison. Only synthetic files in a temporary folder
//! are passed to the two locally installed programs.

use std::{error::Error, fs, ops::Range, path::Path, process::Command};

use reelign_core::{assess, parse_srt};

fn timestamp(ms: u32) -> String {
    format!(
        "00:{:02}:{:02},{:03}",
        ms / 60_000,
        ms / 1_000 % 60,
        ms % 1_000
    )
}

fn write_srt(path: &Path, track: &[Range<u32>]) -> std::io::Result<()> {
    let srt: String = track
        .iter()
        .enumerate()
        .map(|(i, t)| {
            format!(
                "{}\n{} --> {}\nLine {}\n\n",
                i + 1,
                timestamp(t.start),
                timestamp(t.end),
                i + 1
            )
        })
        .collect();
    fs::write(path, srt)
}

fn report(name: &str, reference: &[Range<u32>], actual: &[Range<u32>]) -> u32 {
    assert_eq!(
        reference.len(),
        actual.len(),
        "{name} changed the entry count"
    );
    let mut errors: Vec<_> = reference
        .iter()
        .zip(actual)
        .flat_map(|(a, b)| [a.start.abs_diff(b.start), a.end.abs_diff(b.end)])
        .collect();
    errors.sort_unstable();
    let n = errors.len();
    let median = f64::from(errors[n / 2 - 1]).midpoint(f64::from(errors[n / 2]));
    let p95 = errors[(n * 95).div_ceil(100) - 1];
    let worst = errors[n - 1];
    println!("{name:12} median={median} ms  p95={p95} ms  worst={worst} ms");
    worst
}

#[test]
#[ignore = "requires ffsubsync and alass-cli on PATH"]
fn known_offsets_and_playback_speeds() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let trusted = folder.path().join("reference.srt");
    let input = folder.path().join("input.srt");
    let reference: Vec<_> = (0..72u32)
        .map(|i| {
            let start = 5_200 + 7_000 * i + 71 * i * i % 3_500;
            start..start + 900 + 611 * i % 1_800
        })
        .collect();
    write_srt(&trusted, &reference)?;
    for (name, a, b, delay) in [
        ("unchanged", 1, 1, 0),
        ("early", 1, 1, -1_750),
        ("late", 1, 1, 2_350),
        ("faster", 24, 25, 960),
        ("slower", 25, 24, -925),
    ] {
        println!("{name}");
        let map = |t: u32| ((t * a + b / 2) / b).strict_add_signed(delay);
        let candidate: Vec<_> = reference.iter().map(|t| map(t.start)..map(t.end)).collect();
        write_srt(&input, &candidate)?;
        let fit = assess(&reference, &candidate).map_err(|reason| reason.to_string())?;
        let corrected: Vec<_> = candidate
            .iter()
            .map(|t| Some(fit.alignment.map_ms(t.start)?..fit.alignment.map_ms(t.end)?))
            .collect::<Option<_>>()
            .ok_or("invalid timestamp")?;
        assert!(report("Reelign", &reference, &corrected) <= if a == b { 0 } else { 5 });
        for tool in ["ffsubsync", "alass-cli"] {
            let output = folder.path().join(format!("{name}-{tool}.srt"));
            let mut command = Command::new(tool);
            command.arg(&trusted);
            if tool == "ffsubsync" {
                command.arg("-i").arg(&input).arg("-o");
            } else {
                command.arg(&input);
            }
            let run = command.arg(&output).output()?;
            assert!(
                run.status.success(),
                "{tool}: {}",
                String::from_utf8_lossy(&run.stderr)
            );
            let actual: Vec<_> = parse_srt(&fs::read_to_string(output)?)?
                .into_iter()
                .map(|c| c.timing)
                .collect();
            report(tool, &reference, &actual);
        }
    }
    Ok(())
}
