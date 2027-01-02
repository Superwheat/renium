//! LocalizationTables: the entries Roblox replaces a game's texts with.
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context, Result, bail};
use regex::Regex;
use serde_json::{Map, Value, json};

use super::config::localization_csv_to_json;

/// As many texts as an answer names of those that lack a language.
const NAMED: usize = 5;

pub(crate) type Entry = Map<String, Value>;

pub(crate) fn is_table(file: &Path) -> bool {
    file.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"))
}

/// The entries of a table's `Contents`, without what is empty in them. Studio
/// saves an example as `examples`.
pub(crate) fn entries(contents: &Value) -> Option<Vec<Entry>> {
    let mut entries = serde_json::from_str::<Vec<Entry>>(contents.as_str()?).ok()?;
    for entry in &mut entries {
        if let Some(example) = entry.remove("examples") {
            entry.insert("example".to_string(), example);
        }
        if let Some(values) = entry.get_mut("values").and_then(Value::as_object_mut) {
            values.retain(|_, text| text != "");
        }
        entry.retain(|_, value| *value != "" && *value != json!({}));
    }
    Some(entries)
}

/// `contents` with each example as `example`, where one has it as `examples`:
/// Studio saves it so, and loses it when it loads that.
pub(crate) fn with_examples_to_read(contents: &str) -> Option<String> {
    if !contents.contains("\"examples\"") {
        return None;
    }
    let mut entries = serde_json::from_str::<Vec<Entry>>(contents).ok()?;
    for entry in &mut entries {
        if let Some(example) = entry.remove("examples") {
            entry.entry("example").or_insert(example);
        }
    }
    serde_json::to_string(&entries).ok()
}

/// Whether two tables translate alike: Studio writes the entries in an order
/// of its own.
pub(crate) fn same_entries(left: &Value, right: &Value) -> bool {
    let sorted = |contents| {
        let mut entries = entries(contents)?;
        entries.sort_by_cached_key(|entry| json!(entry).to_string());
        Some(entries)
    };
    sorted(left).is_some_and(|left| sorted(right) == Some(left))
}

pub(crate) fn text<'a>(entry: &'a Entry, key: &str) -> &'a str {
    entry.get(key).and_then(Value::as_str).unwrap_or_default()
}

pub(crate) fn translations(entry: &Entry) -> impl Iterator<Item = (&String, &str)> {
    let values = entry.get("values").and_then(Value::as_object);
    let values = values.into_iter().flatten();
    values.filter_map(|(language, text)| Some((language, text.as_str()?)))
}

/// The languages of these entries, each with the texts that lack it.
pub(crate) fn languages(entries: &[Entry]) -> BTreeMap<&str, Vec<&str>> {
    let all = entries.iter().flat_map(translations);
    let mut lacking = all
        .map(|(language, _)| (language.as_str(), Vec::new()))
        .collect::<BTreeMap<_, _>>();
    for (language, lacking) in &mut lacking {
        let lacks = |entry: &&Entry| !translations(entry).any(|(known, _)| known == language);
        lacking.extend(entries.iter().filter(lacks).map(|entry| {
            let source = text(entry, "source");
            if source.is_empty() {
                text(entry, "key")
            } else {
                source
            }
        }));
    }
    lacking
}

/// `ar lacks 3: Shop, Buy, Close`, a line for each language some texts lack.
pub(crate) fn lacking(entries: &[Entry]) -> Vec<String> {
    let languages = languages(entries).into_iter();
    let lacking = languages.filter(|(_, texts)| !texts.is_empty());
    let line = |(language, texts): (&str, Vec<&str>)| {
        let named = texts.iter().take(NAMED).copied().collect::<Vec<_>>();
        let more = if texts.len() > NAMED { ", …" } else { "" };
        format!(
            "{language} lacks {}: {}{more}",
            texts.len(),
            on_one_line(&named.join(", "))
        )
    };
    lacking.map(line).collect()
}

/// A text with its line breaks written out, as `merged` reads them.
pub(crate) fn on_one_line(text: &str) -> String {
    text.replace('\r', "\\r").replace('\n', "\\n")
}

/// Whether a column goes by a language code: de, fil, pt-br, zh-hans, ar-001.
fn names_language(column: &str) -> bool {
    let mut parts = column.split('-');
    let is_word = |part: &str| part.chars().all(|letter| letter.is_ascii_alphanumeric());
    parts
        .next()
        .is_some_and(|language| matches!(language.len(), 2 | 3) && is_word(language))
        && parts.all(is_word)
}

/// A Source with its {names} left out: two that differ only in those stand for
/// the same texts.
pub(crate) fn unnamed(source: &str) -> String {
    PARAMETER.replace_all(source, "{}").into_owned()
}

static PARAMETER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{(\w+)(?::\w+)?\}").expect("a pattern of this file"));

/// The names in braces of a text, in alphabetical order.
fn parameters(text: &str) -> Vec<&str> {
    let mut names = PARAMETER
        .captures_iter(text)
        .filter_map(|found| Some(found.get(1)?.as_str()))
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    names
}

pub(crate) struct Merged {
    pub(crate) contents: String,
    pub(crate) entries: usize,
    pub(crate) languages: Vec<String>,
    pub(crate) notes: Vec<String>,
}

/// The rows of a CSV file put into the table `held`: a row changes the entry
/// with its key, or with its source and context, and a cell left empty changes
/// nothing.
pub(crate) fn merged(csv: &str, held: Option<&Value>) -> Result<Merged> {
    let rows = localization_csv_to_json(csv)?;
    let rows = rows.replace(r"\\n", r"\n").replace(r"\\r", r"\r");
    let rows = entries(&json!(rows)).unwrap_or_default();
    if rows.is_empty() {
        bail!(
            "The file has no texts. Its first line names the columns, `Source,de,pt-br`, and each line after it has a text and its translations"
        );
    }
    let mut table = match held {
        Some(held) => entries(held).context("The table in the project cannot be read")?,
        None => Vec::new(),
    };
    let mut notes = Vec::new();
    for mut row in rows {
        let source = text(&row, "source").to_string();
        for (language, said) in translations(&row) {
            if !names_language(language) {
                bail!("The column `{language}` names no language. Use its code, as de or pt-br");
            }
            let (wanted, given) = (parameters(&source), parameters(said));
            if !source.is_empty() && wanted != given {
                notes.push(format!(
                    "{language} of \"{source}\" has {}, the source {}",
                    braced(&given),
                    braced(&wanted)
                ));
            }
        }
        let same = |entry: &&mut Entry| match text(&row, "key") {
            "" => ["source", "context"]
                .iter()
                .all(|key| text(entry, key) == text(&row, key)),
            key => text(entry, "key") == key,
        };
        let Some(known) = table.iter_mut().find(same) else {
            table.push(row);
            continue;
        };
        if let Some(Value::Object(given)) = row.remove("values") {
            let values = known.entry("values").or_insert_with(|| json!({}));
            if let Some(values) = values.as_object_mut() {
                values.extend(given);
            }
        }
        known.extend(row);
    }
    notes.extend(lacking(&table));
    let named = languages(&table).into_keys().map(str::to_string);
    Ok(Merged {
        languages: named.collect(),
        entries: table.len(),
        contents: serde_json::to_string(&table)?,
        notes,
    })
}

fn braced(names: &[&str]) -> String {
    if names.is_empty() {
        return "no parameter".to_string();
    }
    let names = names.iter().map(|name| format!("{{{name}}}"));
    names.collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_csv_file_fills_a_table_and_names_what_is_wrong_in_it() {
        let first = merged(
            "\u{feff}Source,de,ar\nShop,Laden,متجر\n\"Buy, now\",\"Kaufen, jetzt\",\nYou have {coins} coins,Du hast {coin} Münzen,\n",
            None,
        )
        .unwrap();
        assert_eq!(
            (first.entries, &first.languages[..]),
            (3, &["ar".to_string(), "de".to_string()][..])
        );
        assert_eq!(
            first.notes,
            [
                "de of \"You have {coins} coins\" has {coin}, the source {coins}",
                "ar lacks 2: Buy, now, You have {coins} coins"
            ]
        );
        let held = json!(first.contents);
        let again = merged(
            "Source,Key,ar\nBuy\\r\\nnow,,اشتر\n\"Buy, now\",,اشتر الآن\nYou have {coins} coins,,لديك {coins} عملة\nClose,,أغلق\n",
            Some(&held),
        )
        .unwrap();
        assert_eq!(again.notes, ["de lacks 2: Buy\\r\\nnow, Close"]);
        let entries = entries(&json!(again.contents)).unwrap();
        assert!(entries.iter().any(|entry| entry["source"] == "Buy\r\nnow"));
        assert_eq!(
            entries[1]["values"],
            json!({ "de": "Kaufen, jetzt", "ar": "اشتر الآن" })
        );

        let studio = r#"[{"key":"","source":"B","context":"","examples":"e","values":{"fr":"b","de":""}},{"source":"A","values":{}}]"#;
        let ours = r#"[{"source":"A"},{"values":{"fr":"b"},"example":"e","source":"B"}]"#;
        assert!(same_entries(&json!(studio), &json!(ours)));
        assert!(!same_entries(&json!(studio), &json!(r#"[{"source":"A"}]"#)));

        for (csv, said) in [
            ("Source,de\n", "no texts"),
            ("Source,German\nShop,Laden\n", "`German`"),
            ("Source,de\nHi, you,Hallo\n", "Row 2"),
        ] {
            let refused = merged(csv, None).err().unwrap().to_string();
            assert!(refused.contains(said), "{refused}");
        }
    }
}
