//! Keep every text answer ahead of captures. Some clients cut a whole
//! reply at 64 KiB, including JSON escaping and inline base64.
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};

use super::{MAX_INLINE_IMAGE_BYTES, text_content, tool_result};
use crate::system::LockRecover;

pub(super) const PAGE: usize = 60 * 1024;
// Claude Code drops the middle of an error reply longer than this.
const ERROR_TEXT: usize = 10_000;
const CACHE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub(super) struct Replies {
    pages: Mutex<VecDeque<(String, String)>>,
    limited: AtomicBool,
}

impl Replies {
    pub(super) fn initialize(&self, params: &Value) {
        let name = params["clientInfo"]["name"].as_str().unwrap_or_default();
        self.limited.store(
            name.to_ascii_lowercase().contains("codex"),
            Ordering::Relaxed,
        );
    }

    pub(super) fn next(&self, token: &str) -> Value {
        let pages = self.pages.lock_recover();
        let Some((_, text)) = pages.iter().find(|(id, _)| id == token).cloned() else {
            return tool_result(
                vec![text_content(
                    "Nothing goes by this token any more: the last 8 pages and answers are kept, none of a call that a later one ended. Run the command again.".into(),
                )],
                true,
            );
        };
        drop(pages);
        tool_result(self.page(text), false)
    }

    fn page(&self, mut text: String) -> Vec<Value> {
        // Count encoded bytes, stopping on a character boundary. Prefer a
        // line boundary so a continued script can be read directly.
        let mut bytes = 0;
        for (i, ch) in text.char_indices() {
            bytes += match ch {
                '\n' | '\r' | '\t' | '"' | '\\' => 2,
                '\0'..='\x1f' => 6,
                _ => ch.len_utf8(),
            };
            if bytes > PAGE - 512 {
                let split = text[..i]
                    .rfind('\n')
                    .filter(|n| *n > i / 2)
                    .map_or(i, |n| n + 1);
                let rest = text.split_off(split);
                if rest.len() > CACHE_BYTES {
                    text.push_str(
                        "\nOutput too large to cache. Narrow the range or select --fields.",
                    );
                } else {
                    let token = crate::app::output::automation_token("page");
                    text.push_str(&format!(
                        "\n{} more bytes. Continue with {}",
                        rest.len(),
                        json!({"more":token})
                    ));
                    let mut pages = self.pages.lock_recover();
                    let mut total =
                        pages.iter().map(|(_, text)| text.len()).sum::<usize>() + rest.len();
                    while pages.len() >= 8 || total > CACHE_BYTES {
                        total -= pages.pop_front().unwrap().1.len();
                    }
                    pages.push_back((token, rest));
                }
                break;
            }
        }
        vec![text_content(text)]
    }

    pub(super) fn image_limit(&self) -> usize {
        if self.limited.load(Ordering::Relaxed) {
            (PAGE - 80) / 4 * 3
        } else {
            MAX_INLINE_IMAGE_BYTES
        }
    }

    /// `failures` says what went wrong. A long reply is not marked as an
    /// error, so it starts with them.
    pub(super) fn finish(
        &self,
        mut content: Vec<Value>,
        images: Vec<Image>,
        failures: &[String],
    ) -> Value {
        // Reserve room for every saved path before inlining anything.
        let capped = self.limited.load(Ordering::Relaxed);
        let mut budget = usize::MAX;
        if capped && !images.is_empty() {
            budget = PAGE.saturating_sub(encoded_len(&content));
            for image in &images {
                budget = budget.saturating_sub(encoded_len(&image.notice) + 1);
            }
        }
        let mut inline = Vec::new();
        for image in images {
            if let Some((bytes, mime)) = image.data
                && bytes.len().div_ceil(3) * 4 + 80 <= budget
            {
                budget -= bytes.len().div_ceil(3) * 4 + 80;
                if let Some((full, shown)) = image.widths
                    && let Some(Value::String(text)) = content[image.beside].get_mut("text")
                {
                    *text = text.replacen(&format!("X,Y@{full}"), &format!("X,Y@{shown}"), 1);
                }
                if let Some(path) = image.own_path
                    && let Some(Value::String(text)) = content[image.beside].get_mut("text")
                {
                    for key in ["path", "shot", "framesReview", "jumpsPicture"] {
                        let named = format!("\"{key}\":{path}");
                        *text = text.replacen(&format!("{named},"), "", 1);
                        *text = text.replacen(&format!(",{named}}}"), "}", 1);
                    }
                }
                inline.push(json!({"type":"image","data":base64::encode(bytes),"mimeType":mime}));
            } else {
                content.push(image.notice);
            }
        }
        let raw_len: usize = content
            .iter()
            .map(|v| v["text"].as_str().unwrap_or_default().len() + 30)
            .sum();
        let long = raw_len > ERROR_TEXT;
        if long && !failures.is_empty() {
            content.insert(0, text_content(failures.join("\n")));
        }
        // Even a control character expands to at most six JSON bytes.
        if raw_len > PAGE || raw_len > PAGE / 6 && encoded_len(&content) > PAGE {
            content = self.page(
                content
                    .iter()
                    .filter_map(|v| v["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        content.extend(inline);
        tool_result(content, !failures.is_empty() && !long)
    }
}

fn encoded_len(value: &impl serde::Serialize) -> usize {
    serde_json::to_vec(value).map_or(PAGE, |json| json.len())
}

pub(super) struct Image {
    notice: Value,
    data: Option<(Vec<u8>, &'static str)>,
    /// The width of the file and of the picture sent, where they differ.
    widths: Option<(usize, usize)>,
    /// The file as JSON has it, where Renium chose its name: beside the picture
    /// itself nobody needs it.
    pub(super) own_path: Option<String>,
    /// The text of the reply that tells of the picture, by its place.
    pub(super) beside: usize,
}

// Read while the step's file still holds this frame. A later capture
// can use the same path. Encode only the frames that will be sent.
pub(super) fn capture(file: &Path, mime: &'static str, limit: usize, full: bool) -> Image {
    const LARGEST_READ: u64 = 64 * 1024 * 1024;
    let len = file.metadata().map_or(0, |m| m.len());
    let read = (len > 0 && len <= if full { limit as u64 } else { LARGEST_READ })
        .then(|| std::fs::read(file).ok())
        .flatten();
    let shrunk = |bytes: Vec<u8>| match crate::system::picture::for_reply(&bytes) {
        Ok(Some((small, from, to))) => (small, Some((from, to))),
        _ => (bytes, None),
    };
    let (bytes, widths) = match read {
        Some(bytes) if !full => shrunk(bytes),
        read => (read.unwrap_or_default(), None),
    };
    Image {
        notice: text_content(format!(
            "Open {} ({len} bytes, inline limit)",
            file.display()
        )),
        data: (!bytes.is_empty() && bytes.len() <= limit).then_some((bytes, mime)),
        widths,
        own_path: crate::system::captures::is_own(file)
            .then(|| json!(file.to_string_lossy()).to_string()),
        beside: 0,
    }
}

#[test]
fn a_long_reply_with_a_failed_step_says_so_first() {
    for (len, marked) in [(5000, true), (20_000, false), (2 * PAGE, false)] {
        let text = vec![text_content("x".repeat(len))];
        let failures = ["step 2 failed: no Door".to_string()];
        let reply = Replies::default().finish(text, Vec::new(), &failures);
        let first = reply["content"][0]["text"].as_str().unwrap();
        assert_eq!(reply["isError"], marked);
        assert_eq!(first.starts_with(&failures[0]), !marked, "{len}");
    }
}

#[test]
fn text_survives_captures_and_continues_without_reexecution() {
    let replies = Replies::default();
    replies.initialize(&json!({"clientInfo":{"name":"codex-mcp-client"}}));
    let image = Image {
        notice: text_content("Open one.png (inline limit)".into()),
        data: Some((vec![0; PAGE], "image/png")),
        widths: None,
        own_path: None,
        beside: 0,
    };
    let original = "one \u{1f608} \"\\\n".repeat(6000);
    let response = replies.finish(
        vec![
            text_content(original.clone()),
            text_content("verdict".into()),
        ],
        vec![image],
        &[],
    );
    assert!(serde_json::to_vec(&response).unwrap().len() < 65500);
    let (beginning, prompt) = response["content"][0]["text"]
        .as_str()
        .unwrap()
        .rsplit_once('\n')
        .unwrap();
    let token: Value =
        serde_json::from_str(prompt.split_once("Continue with ").unwrap().1).unwrap();
    let rest = replies.next(token["more"].as_str().unwrap());
    assert_eq!(replies.next(token["more"].as_str().unwrap()), rest);
    assert_eq!(
        format!(
            "{beginning}{}",
            rest["content"][0]["text"].as_str().unwrap()
        ),
        format!("{original}\nverdict\nOpen one.png (inline limit)")
    );
}
