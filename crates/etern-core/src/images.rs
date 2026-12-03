//! Image references: how a picture travels through a text-only companion.
//!
//! The canonical store, the sync protocol, the journal and the edge window are
//! all plain text — that is what lets an 8k phone model replay a desktop
//! transcript at all. So a message never carries image *bytes*: it carries a
//! reference, `[[images/20260101-090000-photo.png]]`, and the bytes live in the
//! gateway's `images/` sandbox directory.
//!
//! A vision engine, however, wants a multimodal `content` array. [`expand`]
//! performs that translation at request time and nowhere else, so the stored
//! transcript stays text while the engine still sees the picture. Clients
//! supply the bytes ([`ImageSource`]) because only they know where they came
//! from: the desktop reads them off the gateway, the phone fetches them over
//! the LAN.

use serde_json::{json, Value};

/// Marker syntax around a reference. Brackets rather than a bare path so prose
/// that merely *mentions* `images/foo.png` is never mistaken for an attachment.
const OPEN: &str = "[[";
const CLOSE: &str = "]]";

/// Directory a reference must point into. Anything else is not an image
/// reference, which also stops a marker being used to smuggle a `memory/` file
/// into a multimodal request.
pub const IMAGE_DIR: &str = "images/";

/// Extracts the sandbox-relative paths referenced by `text`, in order of
/// appearance, de-duplicated. A reference is only recognised when it names a
/// file inside [`IMAGE_DIR`] with a path-safe name.
pub fn refs(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        let after = &rest[start + OPEN.len()..];
        let Some(end) = after.find(CLOSE) else { break };
        let inner = after[..end].trim();
        rest = &after[end + CLOSE.len()..];
        if !is_reference(inner) {
            continue;
        }
        let path = inner.to_string();
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

/// True when `candidate` is a well-formed reference to a stored image.
pub fn is_reference(candidate: &str) -> bool {
    let path = candidate.trim();
    if !path.starts_with(IMAGE_DIR) || path.len() <= IMAGE_DIR.len() {
        return false;
    }
    // Forward slashes only (the sandbox's own separator in a message), no
    // traversal, no drive letters, no control characters.
    path.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '+' | '~' | '@')
    }) && !path.contains("..")
        && !path.contains("//")
        && !path.ends_with('/')
}

/// Removes every reference marker from `text`, leaving the prose.
///
/// Used where a message is shown or summarised without image access, so the
/// model is never asked to reason about a bracketed filename.
pub fn strip(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(OPEN) {
        out.push_str(&rest[..start]);
        let after = &rest[start + OPEN.len()..];
        match after.find(CLOSE) {
            Some(end) => rest = &after[end + CLOSE.len()..],
            None => {
                // Unterminated marker: keep it verbatim rather than eat the text.
                out.push_str(OPEN);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    // Markers usually sit on their own line in a composed message.
    out.trim().to_string()
}

/// Supplies the `data:` URL for one referenced path.
///
/// Returning `None` means the bytes are unavailable — the phone is offline, or
/// the file was deleted. [`expand`] then leaves that reference as text instead
/// of failing the whole request, because a stale reference in old history must
/// not make the companion unable to answer.
///
/// Deliberately a trait rather than a closure: a `for<'a> Fn(&'a str)` bound
/// makes the call sites fight higher-ranked lifetimes for no benefit.
pub trait ImageSource {
    fn data_url(&self, path: &str) -> Option<String>;
}

/// Builds the multimodal `content` array for `text`, or `None` when there is
/// nothing to expand (no reference, or no bytes for any of them).
///
/// The text part comes first with every marker removed, then one `image_url`
/// part per resolved reference in order. A `None` return means the caller should
/// send the plain string exactly as before.
pub fn expand(text: &str, source: &impl ImageSource) -> Option<Value> {
    let found = refs(text);
    if found.is_empty() {
        return None;
    }
    let mut parts = Vec::with_capacity(found.len() + 1);
    let prose = strip(text);
    if !prose.is_empty() {
        parts.push(json!({ "type": "text", "text": prose }));
    }
    let mut attached = 0usize;
    for path in &found {
        if let Some(url) = source.data_url(path) {
            parts.push(json!({ "type": "image_url", "image_url": { "url": url } }));
            attached += 1;
        }
    }
    if attached == 0 {
        return None;
    }
    // A picture with no caption is a valid request, so the text part is optional.
    Some(Value::Array(parts))
}

/// Lists the references that fall outside a budget of the newest `max`.
///
/// Vision tokens are expensive — a single picture can cost over a thousand —
/// and a 262k window fills fast if every historical attachment is re-sent on
/// every turn. Older pictures stay in the transcript as text, which is also
/// what the edge model sees, so the two tiers agree on what is "in context".
///
/// Takes message contents in chronological order and returns the references to
/// drop; the caller removes them from its own message type, because the desktop
/// and the phone store messages differently.
pub fn stale_refs<'a>(
    contents: impl IntoIterator<Item = &'a str>,
    max: usize,
) -> Vec<String> {
    let per_message: Vec<Vec<String>> = contents.into_iter().map(refs).collect();
    let total: usize = per_message.iter().map(Vec::len).sum();
    if total <= max {
        return Vec::new();
    }
    let mut keep = max;
    let mut stale = Vec::new();
    for found in per_message.iter().rev() {
        if keep >= found.len() {
            keep -= found.len();
            continue;
        }
        // This message straddles the cut: keep its last `keep` references.
        stale.extend(found[..found.len() - keep].iter().cloned());
        keep = 0;
    }
    stale
}

/// Removes exactly the given references from `text`, leaving any others intact.
pub fn remove_refs(text: &str, stale: &[String]) -> String {
    let mut out = text.to_string();
    for path in stale {
        out = out.replace(&format!("{OPEN}{path}{CLOSE}"), "");
    }
    if out != text {
        out = out.trim().to_string();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test source: maps every path through `f`.
    struct Src(Box<dyn Fn(&str) -> Option<String>>);
    impl ImageSource for Src {
        fn data_url(&self, path: &str) -> Option<String> {
            self.0(path)
        }
    }

    fn src(f: impl Fn(&str) -> Option<String> + 'static) -> Src {
        Src(Box::new(f))
    }

    #[test]
    fn references_are_extracted_in_order_without_duplicates() {
        let text = "look [[images/a.png]] and [[images/b.jpg]] again [[images/a.png]]";
        assert_eq!(refs(text), vec!["images/a.png", "images/b.jpg"]);
    }

    #[test]
    fn only_paths_in_the_image_directory_are_references() {
        assert_eq!(refs("secret [[memory/MEMORY.md]]"), Vec::<String>::new());
        assert_eq!(refs("plain [[images]]"), Vec::<String>::new());
        assert_eq!(refs("escape [[images/../secret.txt]]"), Vec::<String>::new());
        assert_eq!(refs("absolute [[C:/windows/a.png]]"), Vec::<String>::new());
    }

    #[test]
    fn prose_mentioning_a_path_is_not_an_attachment() {
        // No brackets, so nothing is expanded.
        assert_eq!(refs("I saved it to images/a.png"), Vec::<String>::new());
    }

    #[test]
    fn an_unterminated_marker_is_left_alone() {
        assert_eq!(refs("broken [[images/a.png"), Vec::<String>::new());
        assert_eq!(strip("broken [[images/a.png"), "broken [[images/a.png");
    }

    #[test]
    fn strip_removes_markers_and_keeps_the_prose() {
        assert_eq!(
            strip("here [[images/a.png]] is the picture"),
            "here  is the picture"
        );
    }

    #[test]
    fn expand_builds_a_multimodal_array_with_the_text_first() {
        let source = src(|path: &str| Some(format!("data:image/png;base64,{}", path.len())));
        let value = expand("what is this [[images/a.png]]?", &source).unwrap();
        let parts = value.as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[0]["text"], "what is this ?");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,12");
    }

    #[test]
    fn expand_returns_none_when_there_is_nothing_to_attach() {
        let none = src(|_path: &str| None);
        assert_eq!(expand("no images here", &none), None);
        // A reference whose bytes are gone must not fail the request.
        assert_eq!(expand("gone [[images/a.png]]", &none), None);
    }

    #[test]
    fn a_picture_with_no_caption_still_expands() {
        let source = src(|_p: &str| Some("data:image/png;base64,AA".to_string()));
        let value = expand("[[images/a.png]]", &source).unwrap();
        let parts = value.as_array().unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0]["type"], "image_url");
    }

    #[test]
    fn only_the_newest_references_survive_the_cap() {
        let contents = [
            "first [[images/1.png]]",
            "second [[images/2.png]]",
            "third [[images/3.png]]",
        ];
        let stale = stale_refs(contents.iter().copied(), 2);
        assert_eq!(stale, vec!["images/1.png"]);
        assert_eq!(remove_refs(contents[0], &stale), "first");
        assert_eq!(remove_refs(contents[1], &stale), contents[1]);
    }

    #[test]
    fn a_zero_cap_drops_every_reference() {
        let stale = stale_refs(["a [[images/1.png]]", "b [[images/2.png]]"], 0);
        assert_eq!(stale, vec!["images/2.png", "images/1.png"]);
    }

    #[test]
    fn a_message_straddling_the_cut_keeps_its_newest_pictures() {
        let stale = stale_refs(["[[images/1.png]] [[images/2.png]] [[images/3.png]]"], 2);
        assert_eq!(stale, vec!["images/1.png"]);
        assert_eq!(
            remove_refs("[[images/1.png]] [[images/2.png]] [[images/3.png]]", &stale),
            "[[images/2.png]] [[images/3.png]]"
        );
    }

    #[test]
    fn nothing_is_stripped_when_the_cap_is_not_exceeded() {
        let stale = stale_refs(
            ["[[images/1.png]]", r#"{"path":"images/2.png"}"#],
            4,
        );
        assert!(stale.is_empty());
        // A tool payload is not marker syntax and must be untouched.
        assert_eq!(
            remove_refs(r#"{"path":"images/2.png"}"#, &stale),
            r#"{"path":"images/2.png"}"#
        );
    }
}
