use std::{fmt, ops::Range};

/// A subtitle entry in its original position on the timeline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cue {
    /// Half-open interval in milliseconds.
    pub timing: Range<u32>,
    /// Literal dialogue and styling, with lines separated by LF.
    pub text: String,
}

/// A failure to read a complete SubRip track. Line numbers start at one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SrtError {
    /// No cue blocks were present.
    Empty,
    /// A block started without a numeric cue label.
    InvalidIndex(usize),
    /// The timing line was absent or malformed.
    InvalidTiming(usize),
    /// A timestamp exceeded the supported millisecond range.
    TimestampOverflow(usize),
    /// The end time did not follow the start time.
    InvalidRange(usize),
    /// The start time preceded the previous cue's start.
    OutOfOrder(usize),
    /// The timing line had no dialogue after it.
    MissingText(usize),
    /// Another timing line appeared inside the cue text.
    MissingSeparator(usize),
}

impl fmt::Display for SrtError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (line, message) = match *self {
            Self::Empty => return f.write_str("SRT contains no subtitle entries"),
            Self::InvalidIndex(line) => (line, "expected a subtitle entry number"),
            Self::InvalidTiming(line) => (
                line,
                "expected HH:MM:SS,mmm --> HH:MM:SS,mmm with minutes and seconds below 60",
            ),
            Self::TimestampOverflow(line) => (line, "timestamp exceeds 1193:02:47,295"),
            Self::InvalidRange(line) => (line, "end time must follow the start time"),
            Self::OutOfOrder(line) => (line, "subtitle starts before the previous entry"),
            Self::MissingText(line) => (line, "expected subtitle text after this timing"),
            Self::MissingSeparator(line) => {
                (line, "expected a blank line between subtitle entries")
            }
        };
        write!(f, "SRT line {line}: {message}")
    }
}

impl std::error::Error for SrtError {}

/// Dialogue without its styling tags.
pub fn without_tags(text: &str) -> String {
    let mut rest = text;
    let mut out = String::new();
    while let Some(at) = rest.find(['<', '{']) {
        let (before, tag) = rest.split_at(at);
        out.push_str(before);
        // "I <3 you" opens no tag.
        let named =
            tag[1..].starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '\\'));
        let end = tag.find(if tag.starts_with('<') { '>' } else { '}' });
        match end.filter(|_| named) {
            Some(end) => rest = &tag[end + 1..],
            None => {
                out.push_str(&tag[..1]);
                rest = &tag[1..];
            }
        }
    }
    out + rest
}

/// Parse a complete UTF-8 SubRip track in file order.
///
/// Cue labels need not be consecutive. Starts may coincide and cues may
/// overlap. Any malformed block invalidates the whole track.
pub fn parse_srt(input: &str) -> Result<Vec<Cue>, SrtError> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut lines = input.lines().enumerate();
    let mut cues: Vec<Cue> = Vec::new();
    while let Some((index, label)) = lines.find(|(_, line)| !line.trim().is_empty()) {
        if !digits(label.trim()) {
            return Err(SrtError::InvalidIndex(index + 1));
        }

        let timing_line = index + 2;
        let (start, end) = lines
            .next()
            .and_then(|(_, line)| line.split_once("-->"))
            .ok_or(SrtError::InvalidTiming(timing_line))?;
        let start = timestamp(start, timing_line)?;
        let end = timestamp(end, timing_line)?;
        if start >= end {
            return Err(SrtError::InvalidRange(timing_line));
        }
        if cues.last().is_some_and(|cue| cue.timing.start > start) {
            return Err(SrtError::OutOfOrder(timing_line));
        }

        let mut text = String::new();
        for (index, line) in lines.by_ref() {
            if line.trim().is_empty() {
                break;
            }
            if let Some((left, right)) = line.split_once("-->")
                && ((timestamp_fields(left).is_some() && timestamp_fields(right).is_some())
                    || timestamp(left, index + 1).is_ok()
                    || timestamp(right, index + 1).is_ok())
            {
                return Err(SrtError::MissingSeparator(index + 1));
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line);
        }
        if text.is_empty() {
            return Err(SrtError::MissingText(timing_line));
        }
        cues.push(Cue {
            timing: start..end,
            text,
        });
    }
    if cues.is_empty() {
        return Err(SrtError::Empty);
    }
    Ok(cues)
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

// Dot fractions can reveal a missing separator even though SubRip requires commas.
fn timestamp_fields(value: &str) -> Option<[&str; 4]> {
    let (hours, rest) = value.trim().split_once(':')?;
    let (minutes, rest) = rest.split_once(':')?;
    let (seconds, millis) = rest.split_once([',', '.'])?;
    let fields = [hours, minutes, seconds, millis];
    fields.iter().all(|field| digits(field)).then_some(fields)
}

fn timestamp(value: &str, line: usize) -> Result<u32, SrtError> {
    let invalid = SrtError::InvalidTiming(line);
    let overflow = SrtError::TimestampOverflow(line);
    let [hours, minutes, seconds, millis] = timestamp_fields(value).ok_or(invalid)?;
    if !value.contains(',')
        || hours.len() < 2
        || minutes.len() != 2
        || seconds.len() != 2
        || millis.len() != 3
    {
        return Err(invalid);
    }
    let field = |value: &str| value.parse::<u32>().map_err(|_| overflow);
    let hours = field(hours)?;
    let minutes = field(minutes)?;
    let seconds = field(seconds)?;
    let millis = field(millis)?;
    if minutes >= 60 || seconds >= 60 {
        return Err(invalid);
    }
    hours
        .checked_mul(3_600_000)
        .and_then(|ms| ms.checked_add(minutes * 60_000 + seconds * 1_000 + millis))
        .ok_or(overflow)
}
