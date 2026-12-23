use reelign_core::{Cue, SrtError, parse_srt};

#[test]
fn preserves_bilingual_text_styles_and_overlaps_in_file_order() {
    let input = concat!(
        "\u{feff}\r\n \t\r\n",
        "  8 \r\n\t01:02:03,004\t-->   01:02:06,010 \r\n",
        "  <i>你好！</i> \r\n{\\an8}Hello --> there!\t\r\n",
        " \t\r\n\r\n",
        "11\r\n01:02:03,004 --> 01:02:04,050\r\n123\r\n",
        "\r\n",
        "12\r\n01:02:04,000 --> 01:02:07,500\r\n再见\r\n\r\n  \r\n",
    );
    assert_eq!(
        parse_srt(input),
        Ok(vec![
            Cue {
                timing: 3_723_004..3_726_010,
                text: "  <i>你好！</i> \n{\\an8}Hello --> there!\t".into(),
            },
            Cue {
                timing: 3_723_004..3_724_050,
                text: "123".into(),
            },
            Cue {
                timing: 3_724_000..3_727_500,
                text: "再见".into(),
            },
        ])
    );
}

#[test]
fn a_time_and_an_arrow_in_dialogue_are_literal_text() -> Result<(), SrtError> {
    let text = "12:34:56 --> Exit\nNext --> 14:22:55";
    let track = parse_srt(&format!("1\n00:00:02,000 --> 00:00:04,000\n{text}"))?;
    assert_eq!(track[0].text, text);
    Ok(())
}

#[test]
fn accepts_the_full_millisecond_range_without_a_final_newline() {
    assert_eq!(
        parse_srt("\u{feff}1\n00:00:00,000 --> 1193:02:47,295\nFirst\nLast"),
        Ok(vec![Cue {
            timing: 0..u32::MAX,
            text: "First\nLast".into(),
        }])
    );
    for end in ["1193:02:47,296", "999999999999999999999999:00:00,000"] {
        let input = format!("1\n00:00:00,000 --> {end}\nOverflow");
        assert_eq!(parse_srt(&input), Err(SrtError::TimestampOverflow(2)));
    }
}

#[test]
fn rejects_non_subrip_timestamps_and_malformed_arrows() {
    for timing in [
        "00:00:00,000 -> 00:00:01,000",
        "00:00:00,000 -->",
        "00:00:00,000 --> 00:00:01,000 trailing",
        "00:60:00,000 --> 01:01:00,000",
        "00:00:60,000 --> 00:01:01,000",
        "00:00:00,000 --> 00:00:01,1000",
        "00:00:00,000 --> 00:00:01,10",
        "00:00:00,000 --> 00:00:01.000",
        "00:00:00,000 --> 00:0:01,000",
        "+1:00:00,000 --> 02:00:00,000",
        "00:00:00,000 --> 00:00:01,０",
    ] {
        let input = format!("1\n{timing}\nText");
        assert_eq!(
            parse_srt(&input),
            Err(SrtError::InvalidTiming(2)),
            "{timing}"
        );
    }
}

#[test]
fn rejects_empty_or_reversed_ranges_and_backward_starts() {
    for end in ["00:00:01,000", "00:00:00,999"] {
        let input = format!("1\n00:00:01,000 --> {end}\nText");
        assert_eq!(parse_srt(&input), Err(SrtError::InvalidRange(2)));
    }
    let input = "1\n00:00:01,000 --> 00:00:02,000\nLate\n\n2\n00:00:00,999 --> 00:00:03,000\nEarly";
    assert_eq!(parse_srt(input), Err(SrtError::OutOfOrder(6)));
}

#[test]
fn rejects_empty_files_and_empty_dialogue() {
    for input in ["", "\u{feff}", " \t\n\r\n"] {
        assert_eq!(parse_srt(input), Err(SrtError::Empty));
    }
    for text in [
        "",
        "\n",
        "\n \t\n",
        "\n\n2\n00:00:03,000 --> 00:00:04,000\nNext",
    ] {
        let input = format!("1\n00:00:00,000 --> 00:00:01,000{text}");
        assert_eq!(parse_srt(&input), Err(SrtError::MissingText(2)));
    }
}

#[test]
fn reports_the_line_of_a_broken_block_instead_of_returning_partial_evidence() {
    let first = "\n1\n00:00:00,000 --> 00:00:01,000\nFirst\n";
    for (tail, error) in [
        ("\ninvalid\n", SrtError::InvalidIndex(6)),
        ("\n2", SrtError::InvalidTiming(7)),
        ("\n2\n\nitem", SrtError::InvalidTiming(7)),
        (
            "\n2\n00:00:02,000 --> 00:00:03,000",
            SrtError::MissingText(7),
        ),
        (
            "2\n00:00:02,000 --> 00:00:03,000\nNext",
            SrtError::MissingSeparator(6),
        ),
        (
            "2\n00:00:02.000 --> 00:00:03.000\nNext",
            SrtError::MissingSeparator(6),
        ),
        (
            "2\n00:00:62,000 --> 00:00:63,000\nNext",
            SrtError::MissingSeparator(6),
        ),
        (
            "00:00:02,000 --> 00:00:03,000\nNext",
            SrtError::MissingSeparator(5),
        ),
    ] {
        assert_eq!(parse_srt(&format!("{first}{tail}")), Err(error), "{tail}");
    }
}

#[test]
fn travel_times_and_clock_ranges_are_dialogue() -> Result<(), SrtError> {
    for text in [
        "10:30: London --> 11:45: Paris",
        "09:00:00 --> 17:00:00",
        "10:30: 2 passengers --> 11:45: 3 passengers",
    ] {
        let input = format!("1\n00:00:00,000 --> 00:00:02,000\n{text}");
        assert_eq!(parse_srt(&input)?[0].text, text);
    }
    Ok(())
}
