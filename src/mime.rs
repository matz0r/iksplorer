//! Readable names of file types ("PNG image", "Rust source code") from the
//! system's shared MIME database, which file managers use too: the type
//! comes from the file name (globs2), its name from the type's XML file.

use std::{
    collections::HashMap,
    env,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

/// Names for types the database lacks or gets wrong for most people: it
/// knows *.ts only as Qt translations and MPEG transport streams.
const OVERRIDES: [(&str, &str); 4] = [
    ("ts", "TypeScript source code"),
    ("tsx", "TypeScript JSX source code"),
    ("mts", "TypeScript source code"),
    ("cts", "TypeScript source code"),
];

#[derive(Default)]
struct Globs {
    /// Whole file names, as "makefile" (lowercase).
    names: HashMap<String, String>,
    /// Endings after "*", as ".tar.gz" (lowercase).
    suffixes: HashMap<String, String>,
    /// Case-sensitive endings, as ".C" (C++, while ".c" is C).
    exact_suffixes: HashMap<String, String>,
    /// Anything else, as "*.so.[0-9]*", in the order of the file (heaviest
    /// first).
    patterns: Vec<(String, String)>,
}

/// The data folders, most important first: $XDG_DATA_HOME, then
/// $XDG_DATA_DIRS.
fn data_dirs() -> Vec<PathBuf> {
    let home = env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let system = env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter()
        .chain(system.split(':').map(PathBuf::from))
        .collect()
}

fn globs() -> &'static Globs {
    static GLOBS: OnceLock<Globs> = OnceLock::new();
    GLOBS.get_or_init(|| {
        let mut globs = Globs::default();
        for dir in data_dirs() {
            if let Ok(text) = std::fs::read_to_string(dir.join("mime/globs2")) {
                parse_globs(&mut globs, &text);
            }
        }
        globs
    })
}

/// Adds the lines of a globs2 file ("weight:type:pattern[:flags]"). The
/// first entry for a pattern wins: the file is sorted by weight and read
/// from the most important folder first.
fn parse_globs(globs: &mut Globs, text: &str) {
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut fields = line.split(':');
        let (Some(_weight), Some(mime), Some(pattern)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let case_sensitive = fields
            .next()
            .is_some_and(|f| f.split(',').any(|f| f == "cs"));
        let mime = mime.to_string();
        let wild = |s: &str| s.contains(['*', '?', '[']);
        if let Some(suffix) = pattern.strip_prefix('*')
            && !wild(suffix)
        {
            if case_sensitive {
                globs.exact_suffixes.entry(suffix.into()).or_insert(mime);
            } else {
                globs.suffixes.entry(suffix.to_lowercase()).or_insert(mime);
            }
        } else if !wild(pattern) {
            globs.names.entry(pattern.to_lowercase()).or_insert(mime);
        } else {
            globs.patterns.push((pattern.to_lowercase(), mime));
        }
    }
}

/// The MIME type for a file name, from its name alone.
fn mime_type<'a>(globs: &'a Globs, name: &str) -> Option<&'a str> {
    let lower = name.to_lowercase();
    if let Some(mime) = globs.names.get(&lower) {
        return Some(mime);
    }
    // Longest ending first: ".tar.gz" before ".gz".
    for (i, _) in name.char_indices().filter(|&(i, _)| i > 0) {
        if let Some(mime) = globs.exact_suffixes.get(&name[i..]) {
            return Some(mime);
        }
        if let Some(mime) = lower.get(i..).and_then(|s| globs.suffixes.get(s)) {
            return Some(mime);
        }
    }
    globs
        .patterns
        .iter()
        .find(|(pattern, _)| glob_match(pattern.as_bytes(), lower.as_bytes()))
        .map(|(_, mime)| mime.as_str())
}

/// Shell-style matching with *, ? and [...] (ranges included).
fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|i| glob_match(rest, &text[i..])),
        Some((b'?', rest)) => !text.is_empty() && glob_match(rest, &text[1..]),
        Some((b'[', rest)) => {
            let Some(end) = rest.iter().position(|&b| b == b']') else {
                return false;
            };
            let (set, rest) = (&rest[..end], &rest[end + 1..]);
            let Some((&c, text)) = text.split_first() else {
                return false;
            };
            let mut i = 0;
            let mut matched = false;
            while i < set.len() {
                if i + 2 < set.len() && set[i + 1] == b'-' {
                    matched |= (set[i]..=set[i + 2]).contains(&c);
                    i += 3;
                } else {
                    matched |= set[i] == c;
                    i += 1;
                }
            }
            matched && glob_match(rest, text)
        }
        Some((&p, rest)) => text.first() == Some(&p) && glob_match(rest, &text[1..]),
    }
}

/// The English name of a MIME type, from its XML file in the database.
fn comment(mime: &str) -> Option<String> {
    static COMMENTS: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    let cache = COMMENTS.get_or_init(Default::default);
    if let Some(known) = cache.lock().unwrap().get(mime) {
        return known.clone();
    }
    let found = data_dirs().iter().find_map(|dir| {
        let xml = std::fs::read_to_string(dir.join("mime").join(format!("{mime}.xml"))).ok()?;
        parse_comment(&xml)
    });
    cache.lock().unwrap().insert(mime.into(), found.clone());
    found
}

/// The first <comment> without xml:lang, entities decoded.
fn parse_comment(xml: &str) -> Option<String> {
    let start = xml.find("<comment>")? + "<comment>".len();
    let end = start + xml[start..].find("</comment>")?;
    let text = xml[start..end]
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The readable type of a file with this name, as "PNG image", if known.
pub fn description(name: &str) -> Option<String> {
    let lower = name.to_lowercase();
    if let Some(ext) = lower.rsplit_once('.').map(|(_, e)| e)
        && let Some(&(_, text)) = OVERRIDES.iter().find(|(e, _)| *e == ext)
    {
        return Some(text.into());
    }
    comment(mime_type(globs(), name)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLOBS: &str = "\
# comment
80:text/html:*.html
55:application/x-compressed-tar:*.tar.gz
50:application/gzip:*.gz
50:text/x-c++src:*.C:cs
50:text/x-csrc:*.c
50:text/x-makefile:makefile
50:application/x-sharedlib:*.so.[0-9]*
";

    #[test]
    fn types_from_names() {
        let mut globs = Globs::default();
        parse_globs(&mut globs, GLOBS);
        let mime = |name| mime_type(&globs, name);
        assert_eq!(mime("Index.HTML"), Some("text/html"));
        assert_eq!(mime("backup.tar.gz"), Some("application/x-compressed-tar"));
        assert_eq!(mime("log.gz"), Some("application/gzip"));
        assert_eq!(mime("main.C"), Some("text/x-c++src"));
        assert_eq!(mime("main.c"), Some("text/x-csrc"));
        assert_eq!(mime("Makefile"), Some("text/x-makefile"));
        assert_eq!(mime("libfoo.so.6"), Some("application/x-sharedlib"));
        assert_eq!(mime("notes"), None);
    }

    #[test]
    fn comments_skip_translations_and_decode_entities() {
        let xml = r#"<mime-type type="x/y">
  <comment>Tom &amp; Jerry document</comment>
  <comment xml:lang="de">Tom-und-Jerry-Dokument</comment>
</mime-type>"#;
        assert_eq!(parse_comment(xml).as_deref(), Some("Tom & Jerry document"));
    }

    #[test]
    fn glob_ranges() {
        assert!(glob_match(b"*.[0-9]", b"page.3"));
        assert!(!glob_match(b"*.[0-9]", b"page.x"));
        assert!(glob_match(b"readme*", b"readme.txt"));
    }

    /// Uses this machine's database, if it has one.
    #[test]
    #[ignore]
    fn system_database() {
        assert_eq!(description("photo.png").as_deref(), Some("PNG image"));
        assert_eq!(
            description("app.ts").as_deref(),
            Some("TypeScript source code")
        );
    }
}
