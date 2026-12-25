use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use crate::ai::stand_in::{Service, honest, listed, matches, refusal, reply};

type Test = Result<(), Box<dyn std::error::Error>>;

const KEY: &str = "sk-private-key";

fn luna(service: &Service) -> Result<Luna, Outage> {
    Luna::new(service.url.clone(), KEY.to_owned().into())
}

fn film(lines: usize) -> (Vec<Phrase>, Vec<Line>) {
    let times = (0..lines as u32).map(|n| 10_000 + n * 4_000);
    let phrases = times.clone().map(|start| Phrase {
        start,
        text: format!("Phrase {start}."),
    });
    let lines = times.map(|start| Line {
        original: start + 2_000..start + 3_500,
        proposed: None,
        text: format!("Phrase {start}."),
    });
    (phrases.collect(), lines.collect())
}

#[tokio::test]
async fn sends_only_words_lines_and_times() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let phrases = [
        Phrase {
            start: 61_250,
            text: "The ferry is late.".into(),
        },
        Phrase {
            start: 3_600_000,
            text: "Nowhere near.".into(),
        },
    ];
    let lines = [Line {
        original: 65_000..66_000,
        proposed: None,
        text: "{\\an8}<i>The ferry</i>\n is late.".into(),
    }];
    let found = luna(&service)?
        .matches(&phrases, &lines, &mut Answers::new())
        .await?;
    assert!(found.complete);
    let [(head, body)] = &service.requests()[..] else {
        return Err("expected one request".into());
    };
    assert!(head.contains(&format!("authorization: bearer {KEY}")));
    assert!(!body.contains(KEY));
    let request: serde_json::Value = serde_json::from_str(body)?;
    assert_eq!(
        request["input"],
        "SPOKEN (id | time | words heard in the film)\nS1 | 1:01.2 | The ferry is late.\n\n\
         SUBTITLE (id | current time, may be wrong | text)\nL1 | 1:05.0 | The ferry / is late.\n"
    );
    assert_eq!(request["model"], "gpt-6-luna");
    assert_eq!(request["store"], false);
    assert_eq!(
        request["prompt_cache_options"],
        serde_json::json!({"mode": "explicit"})
    );
    assert_eq!(request["reasoning"]["effort"], "low");
    assert_eq!(request["text"]["format"]["strict"], true);
    Ok(())
}

#[tokio::test]
async fn long_files_are_asked_about_in_parts() -> Test {
    let service = Service::start(|_, body| honest(body)).await?;
    let (phrases, lines) = film(300);
    let found = luna(&service)?
        .matches(&phrases, &lines, &mut Answers::new())
        .await?;
    assert!(found.complete);
    assert!(found.phrases.into_iter().eq((0..300).map(Some)));
    let mut parts: Vec<_> = service
        .requests()
        .iter()
        .map(|r| listed(&r.1, 'L'))
        .collect();
    parts.sort();
    assert_eq!(
        parts.iter().map(Vec::len).collect::<Vec<_>>(),
        [130, 130, 40]
    );
    // Every part only sees what is said around its own lines.
    assert!(
        service
            .requests()
            .iter()
            .all(|r| listed(&r.1, 'S').len() < 300)
    );
    Ok(())
}

#[tokio::test]
async fn an_unusable_answer_is_asked_for_once_more() -> Test {
    let unfinished = || reply("200 OK", r#"{"status":"incomplete","output":[]}"#);
    let (phrases, lines) = film(3);
    for bad in [
        unfinished(),
        reply("200 OK", "not JSON"),
        // Neither line 4 nor phrase 9 was ever sent.
        matches([(1, 1), (2, 2), (4, 3)]),
        matches([(1, 1), (2, 2), (3, 9)]),
        // Nothing says which of two answers for line 2 is right.
        matches([(1, 1), (2, 2), (2, 3), (3, 3)]),
    ] {
        let asked = AtomicUsize::new(0);
        let first = bad.clone();
        let service = Service::start(move |_, body| match asked.fetch_add(1, Ordering::SeqCst) {
            0 => first.clone(),
            _ => honest(body),
        })
        .await?;
        let found = luna(&service)?
            .matches(&phrases, &lines, &mut Answers::new())
            .await?;
        assert_eq!(found.phrases, [Some(0), Some(1), Some(2)]);
        assert!(found.complete);

        let service = Service::start(move |_, _| bad.clone()).await?;
        let found = luna(&service)?
            .matches(&phrases, &lines, &mut Answers::new())
            .await?;
        assert_eq!(found.phrases, [None; 3]);
        assert!(!found.complete);
        assert_eq!(service.requests().len(), 2);
    }
    // Lines without a match can be zero or left out. That is an answer.
    for (pairs, expected) in [
        (vec![], [None; 3]),
        (vec![(1, 0), (2, 0), (3, 0)], [None; 3]),
        (vec![(1, 1), (3, 0)], [Some(0), None, None]),
    ] {
        let service = Service::start(move |_, _| matches(pairs.clone())).await?;
        let found = luna(&service)?
            .matches(&phrases, &lines, &mut Answers::new())
            .await?;
        assert_eq!((&found.phrases[..], found.complete), (&expected[..], true));
        assert_eq!(service.requests().len(), 1);
    }
    Ok(())
}

#[tokio::test]
async fn only_parts_without_a_usable_answer_are_asked_about_again() -> Test {
    let (phrases, lines) = film(300);
    for (bad, first) in [
        (
            refusal("503 Unavailable", "server_is_overloaded"),
            Err(Outage::Busy),
        ),
        (reply("200 OK", "not JSON"), Ok(false)),
    ] {
        let well = Arc::new(AtomicBool::new(false));
        let better = well.clone();
        let service = Service::start(move |_, body| {
            match body.contains("L300 |") && !better.load(Ordering::SeqCst) {
                true => bad.clone(),
                false => honest(body),
            }
        })
        .await?;
        let luna = luna(&service)?;
        let mut known = Answers::new();
        let found = luna.matches(&phrases, &lines, &mut known).await;
        assert_eq!(found.map(|found| found.complete), first);
        let asked = service.requests().len();

        well.store(true, Ordering::SeqCst);
        let found = luna.matches(&phrases, &lines, &mut known).await?;
        assert!(found.complete);
        assert!(found.phrases.into_iter().eq((0..300).map(Some)));
        let again = &service.requests()[asked..];
        assert_eq!(again.len(), 1);
        assert!(again[0].1.contains("L300 |"));
    }
    Ok(())
}

#[tokio::test]
async fn failures_say_what_to_do_and_only_passing_ones_are_retried() -> Test {
    let (phrases, lines) = film(3);
    for (status, code, outage, requests) in [
        ("401 Unauthorized", "invalid_api_key", Outage::Access, 1),
        ("403 Forbidden", "unsupported_country", Outage::Access, 1),
        ("404 Not Found", "model_not_found", Outage::Access, 1),
        ("400 Bad Request", "model_not_found", Outage::Access, 1),
        (
            "429 Too Many",
            "credit_balance_exhausted",
            Outage::NoCredit,
            1,
        ),
        (
            "429 Too Many",
            "project_spend_limit_exceeded",
            Outage::NoCredit,
            1,
        ),
        ("429 Too Many", "rate_limit_exceeded", Outage::Busy, 3),
        ("503 Unavailable", "server_is_overloaded", Outage::Busy, 3),
    ] {
        let service = Service::start(move |_, _| refusal(status, code)).await?;
        let luna = luna(&service)?;
        assert_eq!(
            luna.matches(&phrases, &lines, &mut Answers::new()).await,
            Err(outage),
            "{code}"
        );
        assert_eq!(service.requests().len(), requests, "{code}");
        assert_eq!(luna.try_key().await, Err(outage), "{code}");
        assert_eq!(service.requests().len(), requests + 1, "{code}");
    }
    // The status alone says that the account was turned away, even if the rest never arrives.
    for status in ["401 Unauthorized", "403 Forbidden"] {
        let cut_off = format!("HTTP/1.1 {status}\r\nContent-Length: 99\r\n\r\n{{");
        let service = Service::start(move |_, _| cut_off.clone().into()).await?;
        let luna = luna(&service)?;
        let refused = Err(Outage::Access);
        assert_eq!(
            luna.matches(&phrases, &lines, &mut Answers::new()).await,
            refused
        );
        assert_eq!(luna.try_key().await, Err(Outage::Access));
        assert_eq!(service.requests().len(), 2, "{status}");
    }
    // A refused text says nothing about the others, unless it is the first small question.
    let service = Service::start(|_, _| refusal("400 Bad Request", "invalid_prompt")).await?;
    let luna = luna(&service)?;
    let found = luna.matches(&phrases, &lines, &mut Answers::new()).await?;
    assert_eq!((found.complete, service.requests().len()), (false, 1));
    assert_eq!(luna.try_key().await, Err(Outage::Refused));
    let body =
        r#"{"status":"completed","output":[{"content":[{"type":"refusal","refusal":"No."}]}]}"#;
    let service = Service::start(move |_, _| reply("200 OK", body)).await?;
    let luna = self::luna(&service)?;
    assert_eq!(luna.try_key().await, Err(Outage::Refused));
    Ok(())
}
