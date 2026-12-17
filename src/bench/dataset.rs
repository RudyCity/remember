use crate::memory::{Result, Turn};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatasetFormat {
    Locomo,
    LongMemEval,
}

impl DatasetFormat {
    pub fn parse(value: &str) -> Result<Self> {
        Ok(match value.to_ascii_lowercase().as_str() {
            "locomo" => Self::Locomo,
            "longmemeval" | "lme" => Self::LongMemEval,
            other => {
                return Err(format!("unknown dataset format '{other}' (locomo|longmemeval)").into())
            }
        })
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Locomo => "locomo",
            Self::LongMemEval => "longmemeval",
        }
    }
}

#[derive(Debug, Clone)]
pub struct BenchQuestion {
    pub category: String,
    pub question: String,
    pub answer: String,
    /// Tags identifying gold evidence entries (dia_id for LoCoMo,
    /// session tags for LongMemEval). Empty = no gold evidence (abstention).
    pub evidence_tags: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct BenchItem {
    pub id: String,
    pub turns: Vec<Turn>,
    pub questions: Vec<BenchQuestion>,
}

fn value_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

/// days-from-civil (Howard Hinnant); returns unix seconds at h:m:s UTC.
pub fn unix_from_civil(year: i64, month: u32, day: u32, secs_of_day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = ((month + 9) % 12) as i64;
    let doy = (153 * mp + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + secs_of_day
}

fn month_number(name: &str) -> Option<u32> {
    Some(match name.to_ascii_lowercase().as_str() {
        "january" | "jan" => 1,
        "february" | "feb" => 2,
        "march" | "mar" => 3,
        "april" | "apr" => 4,
        "may" => 5,
        "june" | "jun" => 6,
        "july" | "jul" => 7,
        "august" | "aug" => 8,
        "september" | "sep" | "sept" => 9,
        "october" | "oct" => 10,
        "november" | "nov" => 11,
        "december" | "dec" => 12,
        _ => return None,
    })
}

/// LoCoMo session timestamps look like "1:56 pm on 8 May, 2023".
pub fn parse_locomo_date(text: &str) -> Option<i64> {
    // "8 May, 2023" part
    let (_, date_part) = text.split_once(" on ")?;
    let mut it = date_part.split_whitespace();
    let day: u32 = it.next()?.trim_end_matches(',').parse().ok()?;
    let month = month_number(it.next()?.trim_end_matches(','))?;
    let year: i64 = it.next()?.trim_end_matches(',').parse().ok()?;
    let mut secs = 0i64;
    if let Some(time_part) = text.split_whitespace().next() {
        let lower = text.to_ascii_lowercase();
        let pm = lower.contains(" pm");
        let mut hm = time_part.split(':');
        let hour: i64 = hm.next()?.parse().ok()?;
        let minute: i64 = hm.next()?.parse().ok()?;
        let hour24 = (hour % 12) + if pm { 12 } else { 0 };
        secs = hour24 * 3600 + minute * 60;
    }
    Some(unix_from_civil(year, month, day, secs))
}

/// LongMemEval timestamps look like "2023/05/20 (Sat) 02:21".
pub fn parse_lme_date(text: &str) -> Option<i64> {
    let mut it = text.split_whitespace();
    let date = it.next()?;
    let mut d = date.split('/');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    // Time may be "(Sat) 02:21" — take the token containing ':'.
    let mut secs = 0i64;
    for token in it {
        if let Some((h, m)) = token.split_once(':') {
            if let (Ok(hour), Ok(minute)) = (h.parse::<i64>(), m.parse::<i64>()) {
                secs = hour * 3600 + minute * 60;
            }
        }
    }
    Some(unix_from_civil(year, month, day, secs))
}

pub fn load_dataset(raw: &str, format: &DatasetFormat) -> Result<Vec<BenchItem>> {
    let root: Value = serde_json::from_str(raw)?;
    let items = root.as_array().ok_or("dataset root must be a JSON array")?;
    let mut out = Vec::new();
    for item in items {
        match format {
            DatasetFormat::Locomo => out.push(parse_locomo_item(item)),
            DatasetFormat::LongMemEval => out.push(parse_lme_item(item)),
        }
    }
    Ok(out)
}

fn parse_locomo_item(item: &Value) -> BenchItem {
    let id = value_to_string(&item["sample_id"]);
    let convo = &item["conversation"];
    let mut sessions: BTreeMap<u32, Vec<Turn>> = BTreeMap::new();
    if let Some(obj) = convo.as_object() {
        for (key, value) in obj {
            let Some(rest) = key.strip_prefix("session_") else {
                continue;
            };
            let Ok(number) = rest.parse::<u32>() else {
                continue;
            };
            let date_text = value_to_string(&convo[format!("session_{number}_date_time")]);
            let occurred_at = parse_locomo_date(&date_text);
            let mut turns = Vec::new();
            if let Some(turns_arr) = value.as_array() {
                for turn in turns_arr {
                    let text = value_to_string(&turn["text"]);
                    if text.trim().is_empty() {
                        continue;
                    }
                    let dia_id = value_to_string(&turn["dia_id"]).to_lowercase();
                    let mut tags = vec![format!("session:{number}")];
                    if !dia_id.is_empty() {
                        tags.push(dia_id);
                    }
                    turns.push(Turn {
                        speaker: value_to_string(&turn["speaker"]),
                        content: text,
                        occurred_at,
                        tags,
                    });
                }
            }
            sessions.insert(number, turns);
        }
    }
    let mut all_turns = Vec::new();
    for (_, mut turns) in sessions {
        all_turns.append(&mut turns);
    }

    let mut questions = Vec::new();
    if let Some(qa) = item["qa"].as_array() {
        for entry in qa {
            let category_num = entry["category"].as_i64().unwrap_or(0);
            let category = match category_num {
                1 => "multi-hop".to_string(),
                2 => "temporal".to_string(),
                3 => "open-domain".to_string(),
                4 => "single-hop".to_string(),
                5 => "adversarial".to_string(),
                other => format!("cat-{other}"),
            };
            let evidence_tags = locomo_evidence_tags(&entry["evidence"]);
            questions.push(BenchQuestion {
                category,
                question: value_to_string(&entry["question"]),
                answer: value_to_string(&entry["answer"]),
                evidence_tags,
            });
        }
    }

    BenchItem {
        id,
        turns: all_turns,
        questions,
    }
}

fn locomo_evidence_tags(evidence: &Value) -> Vec<String> {
    evidence
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .flat_map(|value| value.split(|c: char| !c.is_ascii_alphanumeric() && c != ':'))
        .filter(|tag| {
            let Some((session, turn)) = tag.split_once(':') else {
                return false;
            };
            let Some(session) = session.strip_prefix(['D', 'd']) else {
                return false;
            };
            !session.is_empty()
                && session.bytes().all(|b| b.is_ascii_digit())
                && !turn.is_empty()
                && turn.bytes().all(|b| b.is_ascii_digit())
        })
        .map(str::to_ascii_lowercase)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn parse_lme_item(item: &Value) -> BenchItem {
    let id = value_to_string(&item["question_id"]);
    let dates = item["haystack_dates"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let session_ids = item["haystack_session_ids"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut turns = Vec::new();
    if let Some(sessions) = item["haystack_sessions"].as_array() {
        for (idx, session) in sessions.iter().enumerate() {
            let occurred_at = dates
                .get(idx)
                .and_then(|d| parse_lme_date(&value_to_string(d)));
            let session_tag = session_ids
                .get(idx)
                .map(|s| format!("session:{}", value_to_string(s).to_lowercase()))
                .unwrap_or_else(|| format!("session:{idx}"));
            if let Some(messages) = session.as_array() {
                for message in messages {
                    let text = value_to_string(&message["content"]);
                    if text.trim().is_empty() {
                        continue;
                    }
                    turns.push(Turn {
                        speaker: value_to_string(&message["role"]),
                        content: text,
                        occurred_at,
                        tags: vec![session_tag.clone()],
                    });
                }
            }
        }
    }

    let evidence_tags = item["answer_session_ids"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .map(|e| format!("session:{}", value_to_string(e).to_lowercase()))
                .collect()
        })
        .unwrap_or_default();
    let questions = vec![BenchQuestion {
        category: value_to_string(&item["question_type"]),
        question: value_to_string(&item["question"]),
        answer: value_to_string(&item["answer"]),
        evidence_tags,
    }];

    BenchItem {
        id,
        turns,
        questions,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn locomo_evidence_splits_bundled_dialogue_ids() {
        assert_eq!(
            super::locomo_evidence_tags(&serde_json::json!([
                "D8:6; D9:17",
                "D9:1 D4:4 D4:6",
                "d9:17",
            ])),
            ["d4:4", "d4:6", "d8:6", "d9:1", "d9:17"]
        );
    }
}
