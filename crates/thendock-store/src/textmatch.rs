use thendock_core::{Observation, VisualEvidence};

use crate::util::normalize_text;

fn observation_fields(observation: &Observation) -> [(&'static str, Option<&str>); 5] {
    [
        ("title", observation.title.as_deref()),
        ("app", observation.app.as_deref()),
        ("project", observation.project.as_deref()),
        ("uri", observation.uri.as_deref()),
        ("searchable_text", observation.searchable_text.as_deref()),
    ]
}

pub(crate) fn normalize_query(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(normalize_text(trimmed))
    }
}

pub(crate) fn observation_search_blob(observation: &Observation) -> String {
    observation_fields(observation)
        .into_iter()
        .filter_map(|(_, value)| value)
        .map(normalize_text)
        .collect::<Vec<_>>()
        .join("\u{1f}")
}

pub(crate) fn visual_search_blob(evidence: &VisualEvidence) -> Option<String> {
    evidence
        .ocr_text
        .as_deref()
        .filter(|text| !text.trim().is_empty())
        .map(normalize_text)
}

pub(crate) fn match_observation(
    observation: &Observation,
    normalized_query: &str,
) -> (Vec<String>, Option<String>) {
    let mut matched_fields = Vec::new();
    let mut snippet = None;
    for (field, value) in observation_fields(observation) {
        let Some(value) = value else {
            continue;
        };
        if normalize_text(value).contains(normalized_query) {
            matched_fields.push(field.to_owned());
            if snippet.is_none() {
                snippet = Some(make_snippet(value, normalized_query));
            }
        }
    }
    (matched_fields, snippet)
}

pub(crate) fn match_visual(evidence: &VisualEvidence, normalized_query: &str) -> Option<String> {
    let ocr = evidence.ocr_text.as_deref()?;
    normalize_text(ocr)
        .contains(normalized_query)
        .then(|| make_snippet(ocr, normalized_query))
}

fn make_snippet(text: &str, normalized_query: &str) -> String {
    const BEFORE: usize = 32;
    const AFTER: usize = 80;
    const MAX: usize = 120;
    let Some((match_start, match_end)) = original_match_range(text, normalized_query) else {
        return truncate_chars(text, MAX);
    };
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let match_start_char = chars
        .iter()
        .position(|(offset, _)| *offset >= match_start)
        .unwrap_or(chars.len());
    let match_end_char = chars
        .iter()
        .position(|(offset, _)| *offset >= match_end)
        .unwrap_or(chars.len());
    let start = match_start_char.saturating_sub(BEFORE);
    let desired_end = match_end_char
        .saturating_add(AFTER)
        .max(start.saturating_add(MAX));
    let end = desired_end
        .min(chars.len())
        .max(match_end_char.min(chars.len()));
    let byte_start = chars
        .get(start)
        .map(|(offset, _)| *offset)
        .unwrap_or(text.len());
    let byte_end = chars
        .get(end)
        .map(|(offset, _)| *offset)
        .unwrap_or(text.len());
    let mut snippet = String::new();
    if start > 0 {
        snippet.push_str("...");
    }
    snippet.push_str(&text[byte_start..byte_end]);
    if end < chars.len() {
        snippet.push_str("...");
    }
    snippet
}

fn original_match_range(text: &str, normalized_query: &str) -> Option<(usize, usize)> {
    let mut normalized = String::new();
    let mut character_map = Vec::new();
    for (original_offset, character) in text.char_indices() {
        let normalized_start = normalized.len();
        normalized.extend(character.to_lowercase());
        character_map.push((normalized_start, original_offset));
    }
    let normalized_start = normalized.find(normalized_query)?;
    let normalized_end = normalized_start + normalized_query.len();
    let mut original_start = None;
    let mut original_end = 0;
    for (index, (char_normalized_start, original_offset)) in
        character_map.iter().copied().enumerate()
    {
        let char_normalized_end = character_map
            .get(index + 1)
            .map(|(offset, _)| *offset)
            .unwrap_or(normalized.len());
        if char_normalized_end > normalized_start && char_normalized_start < normalized_end {
            original_start.get_or_insert(original_offset);
            let character = text[original_offset..].chars().next()?;
            original_end = original_offset + character.len_utf8();
        }
    }
    Some((original_start?, original_end))
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut truncated: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        truncated.push_str("...");
    }
    truncated
}

#[cfg(test)]
mod tests {
    use super::{make_snippet, normalize_query};
    use crate::util::normalize_text;

    #[test]
    fn normalization_keeps_punctuation_and_handles_ascii_case() {
        assert_eq!(
            normalize_text("ERROR: E_DEMO (code 42) / Main.RS"),
            "error: e_demo (code 42) / main.rs"
        );
        assert_eq!(normalize_text("报错 检索 打开配置"), "报错 检索 打开配置");
        assert_eq!(normalize_query("  "), None);
    }

    #[test]
    fn snippet_centers_late_match_without_splitting_utf8() {
        let text = format!("{}目标检索内容{}", "前".repeat(90), "后".repeat(90));
        let snippet = make_snippet(&text, "检索");
        assert!(snippet.contains("目标检索内容"));
        assert!(snippet.starts_with("..."));
        assert!(snippet.ends_with("..."));
    }
}
