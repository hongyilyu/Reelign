use std::ops::Range;

use reelign_align::{Alignment, compare};

fn episode(mut seed: u32) -> Vec<Range<u32>> {
    let mut sample = |span| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) % span
    };
    let mut end = 5_000;
    (0..72)
        .map(|_| {
            let start = end + 1_500 + sample(5_000);
            end = start + 700 + sample(2_800);
            start..end
        })
        .collect()
}

#[test]
fn recovers_known_times_on_held_out_cues() {
    let mut reference = Vec::new();
    let mut held_out = Vec::new();
    for (i, cue) in episode(42).into_iter().enumerate() {
        if i % 3 == 1 {
            held_out.extend([cue.start, cue.end]);
        } else {
            reference.push(cue);
        }
    }

    for (name, numerator, denominator, offset_ms) in [
        ("unchanged", 1, 1, 0),
        ("early", 1, 1, 1_750),
        ("late", 1, 1, -2_350),
        ("25/24", 25, 24, 1_375),
        ("24/25", 24, 25, -925),
    ] {
        // Invert the exact frame-rate ratio.
        let candidate_ms =
            |ms: u32| (ms.strict_add_signed(-offset_ms) * denominator + numerator / 2) / numerator;
        let candidate: Vec<_> = reference
            .iter()
            .map(|cue| candidate_ms(cue.start)..candidate_ms(cue.end))
            .collect();
        let fit = compare(&reference, &candidate);
        match (numerator, denominator, offset_ms) {
            (1, 1, 0) => assert_eq!(fit, Alignment::Unchanged, "{name}"),
            (1, 1, _) => assert_eq!(fit, Alignment::Offset(i64::from(offset_ms)), "{name}"),
            _ => assert!(matches!(fit, Alignment::Drift { .. }), "{name} got {fit:?}"),
        }

        let mut errors = Vec::<u32>::new();
        for &expected in &held_out {
            let timestamp = candidate_ms(expected);
            let Some(mapped) = fit.map_ms(timestamp) else {
                panic!("{name} could not map {timestamp} ms with {fit:?}");
            };
            errors.push(mapped.abs_diff(expected));
        }
        errors.sort_unstable();
        let n = errors.len();
        let median = f64::from(errors[n / 2 - 1]).midpoint(f64::from(errors[n / 2]));
        let p95 = errors[(n * 95).div_ceil(100) - 1];
        let worst = errors[n - 1];
        println!(
            "{name} ({n} held-out endpoints) median={median} ms p95={p95} ms worst={worst} ms"
        );
        let limit = if numerator == denominator { 0 } else { 5 };
        assert!(worst <= limit, "{name} exceeded {limit} ms with {fit:?}");
    }
}

#[test]
fn withholds_a_map_for_unreliable_timing() {
    let reference = episode(42);
    let wrong_episode = episode(73);
    let mut insertion = reference.clone();
    for cue in &mut insertion[24..] {
        *cue = cue.start + 8_000..cue.end + 8_000;
    }
    // The second edit rejoins the reference, so the first and last cues still agree.
    let mut shorter_scene = reference.clone();
    for cue in &mut shorter_scene[30..48] {
        *cue = cue.start - 1_200..cue.end - 1_200;
    }

    let cases = [
        ("wrong episode", &reference[..], &wrong_episode[..]),
        ("sparse", &reference[..2], &reference[..2]),
        ("insertion", &reference[..], &insertion[..]),
        ("shorter scene", &reference[..], &shorter_scene[..]),
    ];
    let results =
        cases.map(|(name, reference, candidate)| (name, candidate, compare(reference, candidate)));
    let reviews = results
        .iter()
        .filter(|(_, _, fit)| matches!(fit, Alignment::Review(_)))
        .count();
    println!(
        "Review requested for {reviews}/{} unreliable candidates",
        results.len()
    );
    for (name, candidate, fit) in results {
        assert!(matches!(fit, Alignment::Review(_)), "{name} got {fit:?}");
        for cue in candidate {
            assert_eq!(fit.map_ms(cue.start), None, "{name}");
            assert_eq!(fit.map_ms(cue.end), None, "{name}");
        }
    }
}
