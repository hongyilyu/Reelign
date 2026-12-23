use crate::Cue;
use std::fmt;

/// A malformed ASS/SSA event or a script without dialogue.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssError {
    /// No dialogue events.
    Empty,
    /// Missing or invalid event layout at this one-based line.
    Format(usize),
    /// Invalid dialogue at this one-based line.
    Dialogue(usize),
}

impl fmt::Display for AssError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("ASS/SSA contains no dialogue"),
            Self::Format(n) => write!(
                f,
                "ASS/SSA line {n}: expected Start, End and a final Text field"
            ),
            Self::Dialogue(n) => write!(f, "ASS/SSA line {n}: invalid dialogue or time range"),
        }
    }
}

impl std::error::Error for AssError {}

struct Layout {
    count: usize,
    start: usize,
    end: usize,
}

impl Layout {
    fn parse(fields: &str) -> Option<Self> {
        let names: Vec<_> = fields.split(',').map(str::trim).collect();
        let unique = |name| {
            let mut matches = names
                .iter()
                .enumerate()
                .filter(|(_, s)| s.eq_ignore_ascii_case(name));
            let (i, _) = matches.next()?;
            matches.next().is_none().then_some(i)
        };
        if unique("Text")? != names.len() - 1 || names.contains(&"") {
            return None;
        }
        Some(Self {
            count: names.len(),
            start: unique("Start")?,
            end: unique("End")?,
        })
    }

    fn dialogue(&self, line: &str) -> Option<Cue> {
        // Only the last field can contain commas, including those inside override tags.
        let mut fields = line.splitn(self.count, ',');
        let mut start = None;
        let mut end = None;
        for i in 0..self.count - 1 {
            let field = fields.next()?;
            if i == self.start {
                start = time(field.trim());
            } else if i == self.end {
                end = time(field.trim());
            }
        }
        let text = fields.next()?;
        let timing = start?..end?;
        if timing.start > timing.end {
            return None;
        }
        Some(Cue {
            timing,
            text: text.to_owned(),
        })
    }
}

fn time(s: &str) -> Option<u32> {
    let (h, rest) = s.split_once(':')?;
    let (m, rest) = rest.split_once(':')?;
    let (s, cs) = rest.split_once('.')?;
    if [m, s, cs].iter().any(|v| v.len() != 2)
        || ![h, m, s, cs]
            .iter()
            .all(|v| v.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let m: u32 = m.parse().ok()?;
    let s: u32 = s.parse().ok()?;
    if m >= 60 || s >= 60 {
        return None;
    }
    h.parse::<u32>()
        .ok()?
        .checked_mul(3_600_000)?
        .checked_add(m * 60_000 + s * 1000 + cs.parse::<u32>().ok()? * 10)
}

fn has_dialogue(mut text: &str) -> bool {
    loop {
        text = text.trim_start();
        if let Some(rest) = text.strip_prefix('{')
            && let Some((_, tail)) = rest.split_once('}')
        {
            text = tail;
        } else if [r"\N", r"\n", r"\h"]
            .iter()
            .any(|escape| text.starts_with(escape))
        {
            text = &text[2..];
        } else {
            return !text.is_empty();
        }
    }
}

/// Read dialogue in script order. Preserve literal escapes and override tags.
pub fn parse_ass(input: &str) -> Result<Vec<Cue>, AssError> {
    let mut events = false;
    let mut layout = None;
    let mut cues = Vec::new();
    for (index, line) in input.trim_start_matches('\u{feff}').lines().enumerate() {
        let n = index + 1;
        let line = line.trim_start();
        if line.starts_with('[') {
            events = line.trim_end().eq_ignore_ascii_case("[Events]");
            layout = None;
        } else if events && !line.is_empty() && !line.starts_with(';') {
            let (key, fields) = line.split_once(':').ok_or(AssError::Dialogue(n))?;
            if key.trim().eq_ignore_ascii_case("Format") {
                layout = Some(Layout::parse(fields).ok_or(AssError::Format(n))?);
            } else if key.trim().eq_ignore_ascii_case("Dialogue") {
                let layout = layout.as_ref().ok_or(AssError::Format(n))?;
                let cue = layout.dialogue(fields).ok_or(AssError::Dialogue(n))?;
                if !cue.timing.is_empty() && has_dialogue(&cue.text) {
                    cues.push(cue);
                }
            }
        }
    }
    if cues.is_empty() {
        Err(AssError::Empty)
    } else {
        Ok(cues)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_event_order_overlaps_and_literal_styling() -> Result<(), AssError> {
        let script = "\u{feff}[Script Info]\r\n[Events]\r\nFormat: End, Start, Style, Text\r\n\
                      Comment: not dialogue\r\n\
                      Dialogue: 1:00:04.29,1:00:02.03,Default, {\\pos(1,2)}Hi, Bob\\N你好  \r\n\
                      Dialogue: 1:00:03.00,1:00:01.00,Other,Second\r\n[Fonts]\r\nfont data";
        let cues = parse_ass(script)?;
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].timing, 3_602_030..3_604_290);
        assert_eq!(cues[0].text, r" {\pos(1,2)}Hi, Bob\N你好  ");
        assert_eq!(cues[1].timing, 3_601_000..3_603_000);
        Ok(())
    }

    #[test]
    fn non_displaying_events_do_not_hide_valid_dialogue() -> Result<(), AssError> {
        let blank = "[Events]\nFormat: Start,End,Text\nDialogue: 0:00:00.00,0:00:05.00,\nDialogue: 0:00:02.00,0:00:02.00,hidden";
        assert_eq!(parse_ass(blank), Err(AssError::Empty));
        let blank =
            format!("{blank}\nDialogue: 0:00:00.01,0:00:02.00, {{\\an8}}{{\\i1}}\\N\\h\\n ");
        assert_eq!(parse_ass(&blank), Err(AssError::Empty));
        let cues = parse_ass(&format!("{blank}\nDialogue: 0:00:01.00,0:00:02.00,hello"))?;
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].text, "hello");
        assert_eq!(cues[0].timing, 1000..2000);
        Ok(())
    }

    #[test]
    fn rejects_partial_or_ambiguous_scripts() {
        let original = "[Events]\nFormat: Start,End,Text\nDialogue: 0:00:01.23,0:00:02.34,X";
        for bad in [
            "0:00:60.00",
            "0:60:00.00",
            "0:00:01.234",
            "1193:02:47.30",
            "-1:00:01.00",
            "0:00:02.35",
        ] {
            assert_eq!(
                parse_ass(&format!("{original}\nDialogue: {bad},0:00:02.34,Y")),
                Err(AssError::Dialogue(4))
            );
        }
        for fields in ["Text,Start,End", "Start,Start,End,Text", "Start,Text"] {
            assert_eq!(
                parse_ass(&format!("[Events]\nFormat: {fields}")),
                Err(AssError::Format(2))
            );
        }
        assert_eq!(
            parse_ass("[Events]\nDialogue: bad"),
            Err(AssError::Format(2))
        );
        assert_eq!(parse_ass("Comment: x"), Err(AssError::Empty));
    }
}
