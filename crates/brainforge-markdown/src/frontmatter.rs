//! Typed frontmatter properties, inferred the way Obsidian infers them from values.

use serde::{Deserialize, Serialize};
use serde_yaml_ng::Value;

/// Value of one frontmatter property.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum PropertyValue {
    /// No value (`key:` with nothing after it).
    Empty,
    /// Plain text.
    Text(String),
    /// A list of values, each as text.
    List(Vec<String>),
    /// A number.
    Number(f64),
    /// `true` or `false`.
    Checkbox(bool),
    /// A date, `YYYY-MM-DD`.
    Date(String),
    /// A date and time, `YYYY-MM-DDTHH:MM[:SS]`.
    DateTime(String),
}

/// One `key: value` pair from the frontmatter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Property {
    key: String,
    value: PropertyValue,
}

impl Property {
    /// Property name as written.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// Typed value.
    pub fn value(&self) -> &PropertyValue {
        &self.value
    }
}

/// Parsed frontmatter: typed properties in document order, plus the tags and aliases
/// Obsidian derives from them.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Frontmatter {
    properties: Vec<Property>,
    tags: Vec<String>,
    aliases: Vec<String>,
    valid: bool,
}

impl Frontmatter {
    /// Parse the YAML between the frontmatter fences.
    ///
    /// # Arguments
    ///
    /// * `yaml` - Frontmatter text without the `---` lines
    ///
    /// # Returns
    ///
    /// The properties; YAML that is not a mapping gives an empty, invalid frontmatter.
    pub fn parse(yaml: &str) -> Self {
        let Ok(Value::Mapping(mapping)) = serde_yaml_ng::from_str::<Value>(yaml) else {
            return Self::default();
        };
        let mut frontmatter = Self {
            valid: true,
            ..Self::default()
        };
        for (key, value) in &mapping {
            let key = scalar_text(key).unwrap_or_default();
            match key.as_str() {
                "tags" | "tag" => for_each_scalar(value, &mut |text| {
                    // A single string may list tags separated by commas or spaces.
                    frontmatter.tags.extend(
                        text.split([',', ' '])
                            .map(|tag| tag.trim().trim_start_matches('#'))
                            .filter(|tag| !tag.is_empty())
                            .map(str::to_owned),
                    );
                }),
                "aliases" | "alias" => for_each_scalar(value, &mut |text| {
                    frontmatter.aliases.extend(
                        text.split(',')
                            .map(str::trim)
                            .filter(|alias| !alias.is_empty())
                            .map(str::to_owned),
                    );
                }),
                _ => {}
            }
            frontmatter.properties.push(Property {
                key,
                value: infer(value),
            });
        }
        frontmatter
    }

    /// Properties in document order.
    pub fn properties(&self) -> &[Property] {
        &self.properties
    }

    /// Value of the property named `key` (exact match).
    ///
    /// # Arguments
    ///
    /// * `key` - Property name
    pub fn get(&self, key: &str) -> Option<&PropertyValue> {
        self.properties
            .iter()
            .find(|property| property.key == key)
            .map(Property::value)
    }

    /// Tags from `tags` / `tag`, without `#`.
    pub fn tags(&self) -> &[String] {
        &self.tags
    }

    /// Aliases from `aliases` / `alias`.
    pub fn aliases(&self) -> &[String] {
        &self.aliases
    }

    /// False if the YAML could not be parsed as a mapping.
    pub fn is_valid(&self) -> bool {
        self.valid
    }
}

/// Infer a property type from a YAML value.
fn infer(value: &Value) -> PropertyValue {
    match value {
        Value::Null => PropertyValue::Empty,
        Value::Bool(checked) => PropertyValue::Checkbox(*checked),
        Value::Number(number) => number.as_f64().map_or_else(
            || PropertyValue::Text(number.to_string()),
            PropertyValue::Number,
        ),
        Value::String(text) if is_date(text) => PropertyValue::Date(text.clone()),
        Value::String(text) if is_date_time(text) => PropertyValue::DateTime(text.clone()),
        Value::String(text) => PropertyValue::Text(text.clone()),
        Value::Sequence(items) => {
            PropertyValue::List(items.iter().filter_map(scalar_text).collect())
        }
        Value::Mapping(_) | Value::Tagged(_) => PropertyValue::Text(
            serde_yaml_ng::to_string(value)
                .unwrap_or_default()
                .trim_end()
                .to_owned(),
        ),
    }
}

/// Text of a scalar YAML value.
fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Null | Value::Sequence(_) | Value::Mapping(_) | Value::Tagged(_) => None,
    }
}

/// Call `visit` with each scalar in a value that is a scalar or a list of scalars.
fn for_each_scalar(value: &Value, visit: &mut impl FnMut(&str)) {
    match value {
        Value::Sequence(items) => items.iter().for_each(|item| for_each_scalar(item, visit)),
        other => {
            if let Some(text) = scalar_text(other) {
                visit(&text);
            }
        }
    }
}

/// `YYYY-MM-DD` with plausible month and day.
fn is_date(text: &str) -> bool {
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| bytes[range].iter().all(u8::is_ascii_digit);
    bytes.len() == 10
        && digits(0..4)
        && bytes[4] == b'-'
        && digits(5..7)
        && bytes[7] == b'-'
        && digits(8..10)
        && (1..=12).contains(&text[5..7].parse::<u8>().unwrap_or(0))
        && (1..=31).contains(&text[8..10].parse::<u8>().unwrap_or(0))
}

/// `YYYY-MM-DDTHH:MM` with optional `:SS`.
fn is_date_time(text: &str) -> bool {
    let Some((date, time)) = text.split_once('T') else {
        return false;
    };
    let parts: Vec<&str> = time.split(':').collect();
    is_date(date)
        && (2..=3).contains(&parts.len())
        && parts
            .iter()
            .all(|part| part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_property_types() {
        let yaml = "title: Plan\ncount: 3\nratio: 0.5\ndone: true\ndue: 2026-12-09\nat: 2026-12-09T08:30\nitems: [a, 2]\nempty:\nnested: {x: 1}\nnot_date: 2026-13-01\n";

        let frontmatter = Frontmatter::parse(yaml);

        assert_eq!(
            frontmatter.get("title"),
            Some(&PropertyValue::Text("Plan".into()))
        );
        assert_eq!(frontmatter.get("count"), Some(&PropertyValue::Number(3.0)));
        assert_eq!(frontmatter.get("ratio"), Some(&PropertyValue::Number(0.5)));
        assert_eq!(
            frontmatter.get("done"),
            Some(&PropertyValue::Checkbox(true))
        );
        assert_eq!(
            frontmatter.get("due"),
            Some(&PropertyValue::Date("2026-12-09".into()))
        );
        assert_eq!(
            frontmatter.get("at"),
            Some(&PropertyValue::DateTime("2026-12-09T08:30".into()))
        );
        assert_eq!(
            frontmatter.get("items"),
            Some(&PropertyValue::List(vec!["a".into(), "2".into()]))
        );
        assert_eq!(frontmatter.get("empty"), Some(&PropertyValue::Empty));
        assert_eq!(
            frontmatter.get("nested"),
            Some(&PropertyValue::Text("x: 1".into()))
        );
        assert_eq!(
            frontmatter.get("not_date"),
            Some(&PropertyValue::Text("2026-13-01".into()))
        );
        assert_eq!(frontmatter.properties()[0].key(), "title");
    }

    #[test]
    fn tags_and_aliases_from_all_forms() {
        let frontmatter =
            Frontmatter::parse("tag: 2024 review,x\naliases: [One, '#Two']\ntags: ['#y']\n");

        assert_eq!(frontmatter.tags(), ["2024", "review", "x", "y"]);
        assert_eq!(frontmatter.aliases(), ["One", "#Two"]);
    }

    #[test]
    fn invalid_yaml_is_flagged() {
        assert!(!Frontmatter::parse("tags: [unclosed").is_valid());
        assert!(!Frontmatter::parse("just text").is_valid());
        assert!(Frontmatter::parse("a: 1").is_valid());
    }
}
