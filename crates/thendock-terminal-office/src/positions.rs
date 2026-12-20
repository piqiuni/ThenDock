use serde_json::{Map, Number, Value};
use thiserror::Error;

use crate::office::OfficeApp;

#[derive(Debug, Clone, PartialEq)]
pub struct WordReadingPosition {
    pub page: Option<u32>,
    pub paragraph: Option<u32>,
    pub offset: Option<u32>,
    pub scroll_percent: Option<f64>,
}

impl WordReadingPosition {
    pub fn page(page: u32) -> Self {
        Self {
            page: Some(page),
            paragraph: None,
            offset: None,
            scroll_percent: None,
        }
    }

    pub fn paragraph(paragraph: u32, offset: Option<u32>) -> Self {
        Self {
            page: None,
            paragraph: Some(paragraph),
            offset,
            scroll_percent: None,
        }
    }

    pub fn scroll_percent(percent: f64) -> Self {
        Self {
            page: None,
            paragraph: None,
            offset: None,
            scroll_percent: Some(percent),
        }
    }

    pub fn validate(&self) -> Result<(), PositionParseError> {
        if self.page.is_none()
            && self.paragraph.is_none()
            && self.offset.is_none()
            && self.scroll_percent.is_none()
        {
            return Err(PositionParseError::InvalidValue(
                "Word reading position needs at least one of page, paragraph, offset or scroll_percent"
                    .to_owned(),
            ));
        }
        if self.page == Some(0) || self.paragraph == Some(0) {
            return Err(PositionParseError::InvalidValue(
                "Word page and paragraph numbers start at 1".to_owned(),
            ));
        }
        if let Some(percent) = self.scroll_percent {
            if !percent.is_finite() || !(0.0..=100.0).contains(&percent) {
                return Err(PositionParseError::InvalidValue(
                    "Word scroll_percent must be between 0 and 100".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum OfficePosition {
    Word(WordReadingPosition),
    Excel { sheet: String, cell: String },
    PowerPoint { slide: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PositionParseError {
    #[error("position does not match {expected}")]
    WrongApplication { expected: &'static str },
    #[error("position is missing {0}")]
    MissingField(&'static str),
    #[error("invalid position value: {0}")]
    InvalidValue(String),
}

impl OfficePosition {
    pub fn to_json(&self) -> Value {
        match self {
            Self::Word(position) => {
                let mut map = Map::new();
                map.insert(
                    "kind".to_owned(),
                    Value::String("reading_position".to_owned()),
                );
                if let Some(page) = position.page {
                    map.insert("page".to_owned(), Value::from(page));
                }
                if let Some(paragraph) = position.paragraph {
                    map.insert("paragraph".to_owned(), Value::from(paragraph));
                }
                if let Some(offset) = position.offset {
                    map.insert("offset".to_owned(), Value::from(offset));
                }
                if let Some(percent) = position.scroll_percent {
                    if let Some(number) = Number::from_f64(percent) {
                        map.insert("scroll_percent".to_owned(), Value::Number(number));
                    }
                }
                Value::Object(map)
            }
            Self::Excel { sheet, cell } => {
                let mut map = Map::new();
                map.insert("sheet".to_owned(), Value::String(sheet.clone()));
                map.insert("cell".to_owned(), Value::String(cell.clone()));
                Value::Object(map)
            }
            Self::PowerPoint { slide } => {
                let mut map = Map::new();
                map.insert("slide".to_owned(), Value::from(*slide));
                Value::Object(map)
            }
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::Word(position) => {
                let mut parts = Vec::new();
                if let Some(page) = position.page {
                    parts.push(format!("page {page}"));
                }
                if let Some(paragraph) = position.paragraph {
                    parts.push(format!("paragraph {paragraph}"));
                }
                if let Some(offset) = position.offset {
                    parts.push(format!("offset {offset}"));
                }
                if let Some(percent) = position.scroll_percent {
                    parts.push(format!("scroll {percent:.1}%"));
                }
                format!("Word reading position ({})", parts.join(", "))
            }
            Self::Excel { sheet, cell } => {
                format!("Excel sheet {sheet:?}, cell {cell}")
            }
            Self::PowerPoint { slide } => format!("PowerPoint slide {slide}"),
        }
    }
}

pub fn parse_office_position(
    app: OfficeApp,
    value: &Value,
) -> Result<OfficePosition, PositionParseError> {
    match app {
        OfficeApp::Word => parse_word(value).map(OfficePosition::Word),
        OfficeApp::Excel => parse_excel(value),
        OfficeApp::PowerPoint => parse_powerpoint(value),
    }
}

fn parse_word(value: &Value) -> Result<WordReadingPosition, PositionParseError> {
    let object = value.as_object().ok_or_else(|| {
        PositionParseError::InvalidValue("Word position must be a JSON object".to_owned())
    })?;
    for nested_key in ["reading_position", "readingPosition", "position"] {
        if let Some(nested) = object.get(nested_key) {
            if nested.is_object() {
                return parse_word(nested);
            }
        }
    }
    let position = WordReadingPosition {
        page: optional_u32(object, &["page", "page_number", "pageNumber"])?,
        paragraph: optional_u32(
            object,
            &[
                "paragraph",
                "paragraph_number",
                "paragraphNumber",
                "paragraph_index",
            ],
        )?,
        offset: optional_u32(
            object,
            &["offset", "character", "character_offset", "characterOffset"],
        )?,
        scroll_percent: optional_percent(
            object,
            &["scroll_percent", "scrollPercent", "percent", "scroll"],
        )?,
    };
    position.validate()?;
    Ok(position)
}

fn optional_u32(
    object: &Map<String, Value>,
    keys: &[&str],
) -> Result<Option<u32>, PositionParseError> {
    for key in keys {
        if let Some(value) = object.get(*key) {
            return parse_u32(value).map(Some).ok_or_else(|| {
                PositionParseError::InvalidValue(format!("{key} must be a positive integer"))
            });
        }
    }
    Ok(None)
}

fn optional_percent(
    object: &Map<String, Value>,
    keys: &[&str],
) -> Result<Option<f64>, PositionParseError> {
    for key in keys {
        if let Some(value) = object.get(*key) {
            let parsed = value.as_f64().or_else(|| {
                value
                    .as_str()
                    .and_then(|text| text.trim().parse::<f64>().ok())
            });
            return parsed.map(Some).ok_or_else(|| {
                PositionParseError::InvalidValue(format!("{key} must be a number"))
            });
        }
    }
    Ok(None)
}

fn parse_u32(value: &Value) -> Option<u32> {
    match value {
        Value::Number(number) => number
            .as_u64()
            .and_then(|number| u32::try_from(number).ok()),
        Value::String(text) => text.trim().parse::<u32>().ok(),
        _ => None,
    }
}

fn parse_excel(value: &Value) -> Result<OfficePosition, PositionParseError> {
    let object = value.as_object().ok_or_else(|| {
        PositionParseError::InvalidValue("Excel position must be a JSON object".to_owned())
    })?;
    let sheet = first_string(object, &["sheet", "worksheet", "sheet_name", "sheetName"])
        .ok_or(PositionParseError::MissingField("sheet"))?;
    let cell = first_string(
        object,
        &["cell", "address", "active_cell", "activeCell", "range"],
    )
    .ok_or(PositionParseError::MissingField("cell"))?;
    if !valid_sheet_name(&sheet) {
        return Err(PositionParseError::InvalidValue(
            "Excel sheet name is empty or contains invalid characters".to_owned(),
        ));
    }
    if !valid_excel_cell(&cell) {
        return Err(PositionParseError::InvalidValue(
            "Excel cell must be a single A1-style address".to_owned(),
        ));
    }
    Ok(OfficePosition::Excel { sheet, cell })
}

fn first_string(object: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = object.get(*key).and_then(Value::as_str) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn valid_sheet_name(sheet: &str) -> bool {
    !sheet.is_empty()
        && sheet.chars().count() <= 31
        && !sheet.starts_with('\'')
        && !sheet.ends_with('\'')
        && !sheet
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '[' | ']' | ':' | '*' | '?' | '/' | '\\'))
}

fn valid_excel_cell(cell: &str) -> bool {
    let bytes = cell.as_bytes();
    let mut index = 0;
    if bytes.get(index) == Some(&b'$') {
        index += 1;
    }
    let column_start = index;
    while index < bytes.len() && bytes[index].is_ascii_alphabetic() && index - column_start < 3 {
        index += 1;
    }
    if index == column_start {
        return false;
    }
    let mut column = 0u32;
    for byte in &bytes[column_start..index] {
        column = column * 26 + u32::from(byte.to_ascii_uppercase() - b'A' + 1);
    }
    if column == 0 || column > 16_384 {
        return false;
    }
    if bytes.get(index) == Some(&b'$') {
        index += 1;
    }
    let row_start = index;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        index += 1;
    }
    if index == row_start || index != bytes.len() {
        return false;
    }
    let row = cell[row_start..].parse::<u32>().unwrap_or(0);
    (1..=1_048_576).contains(&row)
}

fn parse_powerpoint(value: &Value) -> Result<OfficePosition, PositionParseError> {
    if let Some(slide) = parse_u32(value) {
        return valid_slide(OfficePosition::PowerPoint { slide });
    }
    let object = value.as_object().ok_or_else(|| {
        PositionParseError::InvalidValue(
            "PowerPoint position must be an object or slide number".to_owned(),
        )
    })?;
    if let Some(nested) = object.get("slide").filter(|nested| nested.is_object()) {
        return parse_powerpoint(nested);
    }
    let slide = ["slide", "slide_number", "slideNumber", "index", "number"]
        .iter()
        .find_map(|key| object.get(*key).and_then(parse_u32))
        .ok_or(PositionParseError::MissingField("slide"))?;
    valid_slide(OfficePosition::PowerPoint { slide })
}

fn valid_slide(position: OfficePosition) -> Result<OfficePosition, PositionParseError> {
    match position {
        OfficePosition::PowerPoint { slide: 0 } => Err(PositionParseError::InvalidValue(
            "PowerPoint slides are numbered from 1".to_owned(),
        )),
        other => Ok(other),
    }
}
