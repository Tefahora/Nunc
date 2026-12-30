//! Reading, changing and searching files. A file keeps its encoding and its line endings.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    os::windows::ffi::OsStrExt,
    path::{Component, Path, PathBuf, Prefix},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use tokio_util::sync::CancellationToken;
use windows_sys::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};

const LARGEST: u64 = 10 * 1024 * 1024;
const LINES: usize = 2_000;
const PAGE: usize = 50_000;
const LONGEST_LINE: usize = 2_000;
const FOUND: usize = 200;
const LONGEST_SEARCH: Duration = Duration::from_secs(30);

/// The other computer that a path names, with its shared folder.
fn share(path: &Path) -> Option<String> {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::UNC(..) => Some(prefix.as_os_str().to_string_lossy().to_lowercase()),
            _ => None,
        },
        _ => None,
    }
}

pub fn is_remote(path: &Path) -> bool {
    share(path).is_some()
}

/// The real place of a folder that the user chose, also on another computer.
pub fn chosen(path: &str) -> Result<PathBuf> {
    let itself = Path::new(path);
    real(path, if is_remote(itself) { itself } else { Path::new("C:/") })
}

/// The real place of a path, its links followed as far as it exists. Another computer is not
/// reached, unless `cwd` is there: to look for a file already tells it something.
pub fn real(path: &str, cwd: &Path) -> Result<PathBuf> {
    // The way Git Bash writes `C:\`.
    let mut letters = path.chars();
    let bash = letters.next() == Some('/')
        && letters.next().is_some_and(|drive| drive.is_ascii_alphabetic())
        && matches!(letters.next(), None | Some('/'));
    let path = match bash {
        true => format!("{}:/{}", &path[1..2], path.get(3..).unwrap_or("")),
        false => path.into(),
    };
    // Behind `\\?\`, Windows reads a path to the letter: `..` and `/` would pass for names.
    let path = plain(Path::new(&path.replace('/', "\\")));
    let whole = std::path::absolute(cwd.join(path))?;
    for part in whole.components() {
        match part {
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(_) | Prefix::UNC(..) => {}
                _ => bail!("this is a device, not a file"),
            },
            // `.git::$INDEX_ALLOCATION` is `.git`, and `a.txt:b` hides in `a.txt`.
            Component::Normal(name) if name.to_string_lossy().contains(':') => {
                bail!("a name cannot have a colon: {}", name.display())
            }
            _ => {}
        }
    }
    if is_remote(&whole) && share(&whole) != share(cwd) {
        return Ok(whole);
    }
    let mut there = whole.as_path();
    let mut rest = Vec::new();
    loop {
        match there.canonicalize() {
            Ok(real) => {
                let mut real = plain(&real);
                real.extend(rest.iter().rev());
                return Ok(real);
            }
            // A link that leads nowhere must not pass for a new file.
            Err(_) if there.symlink_metadata().is_ok() => {
                bail!("cannot follow {}", there.display())
            }
            Err(_) => {
                rest.push(there.file_name().context("no such place")?);
                there = there.parent().context("no such place")?;
            }
        }
    }
}

/// Without the `\\?\` that Windows adds, which other programs do not read.
fn plain(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.into(),
        _ => match text.strip_prefix(r"\\?\UNC\") {
            Some(rest) => format!(r"\\{rest}").into(),
            None => path.into(),
        },
    }
}

/// Files where keys usually are: they leave for the provider only if the user agrees.
pub fn is_secret(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    // A copy holds the same.
    let copies = ["~", ".bak", ".old", ".orig", ".save"];
    let name = copies.iter().find_map(|end| name.strip_suffix(end)).unwrap_or(&name);
    let example = [".example", ".sample", ".template"].iter().any(|end| name.ends_with(end));
    let after = name.strip_prefix(".env");
    let data = [".json", ".yaml", ".yml", ".toml", ".ini", ".xml", ".txt", ".properties"];
    let named = after.is_some_and(|it| it == "rc" || !it.starts_with(char::is_alphabetic))
        || ["id_rsa", "id_ed25519", "id_ecdsa", "id_dsa"].iter().any(|it| name.starts_with(it))
        || [".npmrc", ".netrc", "_netrc", ".pypirc", ".pgpass"].contains(&name)
        || name.contains("credentials")
        || (name.starts_with("secrets.") || name.starts_with("service-account"))
            && data.iter().any(|end| name.ends_with(end))
        || [".env", ".pem", ".key", ".pfx", ".p12", ".ppk", ".jks", ".keystore", ".kdbx"]
            .iter()
            .any(|end| name.ends_with(end));
    named && !example
}

/// Files that decide what Git runs: changing one is like running a command.
pub fn is_git(path: &Path) -> bool {
    path.components().any(|part| match part {
        Component::Normal(name) => name.eq_ignore_ascii_case(".git"),
        _ => false,
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Encoding {
    Utf8,
    Utf8Mark,
    Utf16Little,
    Utf16Big,
    /// Windows-1252, as old Windows editors write.
    Western,
}

pub struct Text {
    pub text: String,
    encoding: Encoding,
    /// Of the bytes: tells whether the file has changed.
    pub print: u64,
}

/// Bytes 0x80 to 0x9F of Windows-1252. The five without a letter keep their number.
const WESTERN: [char; 32] = [
    '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8d}', 'Ž', '\u{8f}',
    '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9d}', 'ž', 'Ÿ',
];

fn print(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn decode(bytes: &[u8]) -> Option<(String, Encoding)> {
    let wide = |bytes: &[u8], read: fn([u8; 2]) -> u16| {
        let (pairs, rest) = bytes.as_chunks::<2>();
        let letters: Vec<u16> = pairs.iter().map(|pair| read(*pair)).collect();
        String::from_utf16(&letters).ok().filter(|_| rest.is_empty())
    };
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return Some((wide(rest, u16::from_le_bytes)?, Encoding::Utf16Little));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return Some((wide(rest, u16::from_be_bytes)?, Encoding::Utf16Big));
    }
    if bytes.contains(&0) {
        return None;
    }
    let (body, encoding) = match bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        Some(rest) => (rest, Encoding::Utf8Mark),
        None => (bytes, Encoding::Utf8),
    };
    if let Ok(text) = std::str::from_utf8(body) {
        return Some((text.into(), encoding));
    }
    let letters = bytes.iter().map(|byte| match byte {
        0x80..=0x9F => WESTERN[*byte as usize - 0x80],
        _ => *byte as char,
    });
    Some((letters.collect(), Encoding::Western))
}

fn encode(text: &str, encoding: Encoding) -> Result<Vec<u8>> {
    Ok(match encoding {
        Encoding::Utf8 => text.into(),
        Encoding::Utf8Mark => [&[0xEF, 0xBB, 0xBF], text.as_bytes()].concat(),
        Encoding::Utf16Little => {
            [0xFF, 0xFE].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect()
        }
        Encoding::Utf16Big => {
            [0xFE, 0xFF].into_iter().chain(text.encode_utf16().flat_map(u16::to_be_bytes)).collect()
        }
        Encoding::Western => text
            .chars()
            .map(|letter| {
                let special = WESTERN.iter().position(|known| *known == letter);
                match (special, u32::from(letter)) {
                    (Some(place), _) => Ok(0x80 + place as u8),
                    (None, code @ (0..=0x7F | 0xA0..=0xFF)) => Ok(code as u8),
                    _ => bail!("this file is in Windows-1252, which has no {letter:?}"),
                }
            })
            .collect::<Result<_>>()?,
    })
}

pub fn load(path: &Path) -> Result<Text> {
    let about =
        std::fs::metadata(path).with_context(|| format!("cannot open {}", path.display()))?;
    if about.is_dir() {
        bail!("{} is a folder: use find_files", path.display());
    }
    if about.len() > LARGEST {
        bail!("{} is larger than 10 MB: use search or the terminal", path.display());
    }
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let (text, encoding) = decode(&bytes).context("this file is not a text")?;
    Ok(Text { text, encoding, print: print(&bytes) })
}

/// One page of a file, with the numbers of its lines.
pub fn page(text: &str, from: usize, count: usize) -> String {
    let total = text.lines().count();
    if total == 0 {
        return "(empty file)".into();
    }
    let from = from.max(1);
    let mut page = String::new();
    let mut next = from;
    for (index, line) in text.lines().enumerate().skip(from - 1).take(count.min(LINES)) {
        let cut = line.floor_char_boundary(LONGEST_LINE);
        let more = if cut < line.len() { " [line cut]" } else { "" };
        let line = format!("{:>5}\t{}{more}\n", index + 1, &line[..cut]);
        if page.len() + line.len() > PAGE {
            break;
        }
        page.push_str(&line);
        next = index + 2;
    }
    if from > total {
        return format!("(the file has only {total} lines)");
    }
    if next <= total {
        page.push_str(&format!(
            "[lines {from} to {} of {total}: go on with offset {next}]",
            next - 1
        ));
    }
    page
}

/// The file after an edit.
pub struct Edit {
    pub bytes: Vec<u8>,
    pub places: usize,
    pub line: usize,
}

fn ending(text: &str) -> &'static str {
    let windows = text.matches("\r\n").count();
    if windows * 2 > text.matches('\n').count() { "\r\n" } else { "\n" }
}

fn with_ending(text: &str, ending: &str) -> String {
    text.replace("\r\n", "\n").replace('\n', ending)
}

pub fn edit(file: &Text, old: &str, new: &str, all: bool) -> Result<Edit> {
    if old.is_empty() {
        bail!("old_text is empty: use write_file for a new file");
    }
    let ending = ending(&file.text);
    let new = with_ending(new, ending);
    // As the file mostly is, else as given: a file can mix both.
    let usual = with_ending(old, ending);
    let old = if file.text.contains(&usual) { usual } else { old.into() };
    if old == new {
        bail!("old_text and new_text are the same");
    }
    let places = file.text.matches(&old).count();
    if places == 0 {
        bail!("old_text was not found: read the file again and copy it exactly, spaces included");
    }
    if places > 1 && !all {
        bail!("old_text is there {places} times: add lines around it, or set all to true");
    }
    let at = file.text.find(&old).unwrap_or(0);
    let count = if all { usize::MAX } else { 1 };
    Ok(Edit {
        bytes: encode(&file.text.replacen(&old, &new, count), file.encoding)?,
        places,
        line: file.text[..at].matches('\n').count() + 1,
    })
}

/// The bytes of a whole new content, as the file was before.
pub fn rewrite(before: Option<&Text>, content: &str) -> Result<Vec<u8>> {
    match before {
        Some(file) => encode(&with_ending(content, ending(&file.text)), file.encoding),
        None => Ok(content.into()),
    }
}

/// Writes only if the file is still the one that was read. Gives its new print.
pub fn save(path: &Path, bytes: &[u8], before: Option<u64>) -> Result<u64> {
    let now = match std::fs::read(path) {
        Ok(bytes) => Some(print(&bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if now != before {
        bail!("the file changed meanwhile: read it again");
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    let done = if now.is_some() { replace(path, bytes) } else { std::fs::write(path, bytes) };
    done.with_context(|| format!("cannot write {}", path.display()))?;
    Ok(print(bytes))
}

/// The old content stays until the new one is whole on the disk. The rights of the file are kept.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let draft = path.with_file_name(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));
    let written = std::fs::File::create_new(&draft).and_then(|mut file| {
        std::io::Write::write_all(&mut file, bytes)?;
        file.sync_all()
    });
    let wide = |path: &Path| path.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (old, new) = (wide(path), wide(&draft));
    let none = std::ptr::null();
    // SAFETY: the names end with 0 and live until the call returns.
    let done = written.is_ok()
        && unsafe {
            let flags = REPLACEFILE_IGNORE_MERGE_ERRORS;
            ReplaceFileW(old.as_ptr(), new.as_ptr(), none, flags, none.cast(), none.cast())
        } != 0;
    if done {
        return Ok(());
    }
    // A program may hold the file, or the disk may not know how to replace. With a full disk, the
    // old content is left alone.
    let last = written.and_then(|()| std::fs::write(path, bytes));
    let _ = std::fs::remove_file(&draft);
    last
}

/// The files of a project, without those that Git ignores.
pub fn walk(folder: &Path) -> ignore::Walk {
    ignore::WalkBuilder::new(folder)
        .hidden(false)
        .require_git(false)
        .filter_entry(|entry| entry.file_name() != ".git")
        .sort_by_file_name(|one, two| one.cmp(two))
        .build()
}

/// Changes when a file of the project is added, changed or removed.
pub fn state(folder: &Path) -> u64 {
    let mut state = DefaultHasher::new();
    for entry in walk(folder).filter_map(Result::ok) {
        // The date of a folder also tells of files that Git ignores.
        if let Some(about) = entry.metadata().ok().filter(|about| about.is_file()) {
            (entry.path(), about.len(), about.modified().ok()).hash(&mut state);
        }
    }
    state.finish()
}

/// A pattern without a folder is looked for everywhere.
fn matcher(glob: &str) -> Result<globset::GlobMatcher> {
    let glob = glob.replace('\\', "/");
    let glob = if glob.contains('/') { glob } else { format!("**/{glob}") };
    let glob = globset::GlobBuilder::new(glob.trim_start_matches("./"))
        .literal_separator(true)
        .case_insensitive(true)
        .build()
        .context("bad glob")?;
    Ok(glob.compile_matcher())
}

/// Files under `folder` that a glob names, relative to it.
fn files<'a>(
    folder: &'a Path,
    glob: Option<&str>,
    cancel: &'a CancellationToken,
) -> Result<impl Iterator<Item = (PathBuf, String)> + use<'a>> {
    let glob = glob.map(matcher).transpose()?;
    if !folder.exists() {
        bail!("{} does not exist", folder.display());
    }
    let start = Instant::now();
    Ok(walk(folder)
        .take_while(move |_| !cancel.is_cancelled() && start.elapsed() < LONGEST_SEARCH)
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_some_and(|kind| kind.is_file()))
        .filter_map(move |entry| {
            let path = entry.into_path();
            let short = path.strip_prefix(folder).unwrap_or(&path);
            // Searching in one file only: its own name.
            let short =
                if short.as_os_str().is_empty() { Path::new(path.file_name()?) } else { short };
            let short = short.to_string_lossy().replace('\\', "/");
            let wanted = glob.as_ref().is_none_or(|glob| glob.is_match(&short));
            wanted.then_some((path, short))
        }))
}

/// A path as the other tools take it: from the project, or whole.
fn told(path: &Path, root: &Path) -> String {
    path.strip_prefix(root).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

pub fn find(folder: &Path, root: &Path, glob: &str, cancel: &CancellationToken) -> Result<String> {
    let found = files(folder, Some(glob), cancel)?.map(|(path, _)| told(&path, root));
    let mut found: Vec<_> = found.take(FOUND * 5 + 1).collect();
    if found.is_empty() {
        return Ok("no file".into());
    }
    if found.len() > FOUND * 5 {
        found.pop();
        found.push("[more files: use a narrower pattern]".into());
    }
    Ok(found.join("\n"))
}

pub fn search(
    folder: &Path,
    root: &Path,
    pattern: &str,
    glob: Option<&str>,
    cancel: &CancellationToken,
) -> Result<String> {
    let pattern = regex::Regex::new(pattern).context("bad pattern")?;
    let start = Instant::now();
    let mut found = Vec::new();
    let mut hidden = 0;
    'files: for (path, short) in files(folder, glob, cancel)? {
        // The settings of Nunc may hold some too, when the home of the user is the project.
        if is_secret(&path) || short.split('/').any(|part| part.eq_ignore_ascii_case(".nunc")) {
            hidden += 1;
            continue;
        }
        let Ok(file) = load(&path) else { continue };
        for (index, line) in file.text.lines().enumerate() {
            if !pattern.is_match(line) {
                continue;
            }
            if found.len() == FOUND {
                found.push("[more matches: use a narrower pattern or a glob]".into());
                break 'files;
            }
            let line = line.trim();
            let cut = line.floor_char_boundary(300);
            found.push(format!("{}:{}: {}", told(&path, root), index + 1, &line[..cut]));
        }
    }
    if found.is_empty() {
        found.push("no match".into());
    }
    if start.elapsed() >= LONGEST_SEARCH {
        found.push("[stopped after 30 s: search in a smaller folder]".into());
    }
    if hidden > 0 {
        found.push(format!("[{hidden} files that may hold keys were not searched]"));
    }
    Ok(found.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(bytes: &[u8]) -> Text {
        let (text, encoding) = decode(bytes).unwrap();
        Text { text, encoding, print: print(bytes) }
    }

    #[test]
    fn an_edit_keeps_the_encoding_and_the_line_endings() {
        let wide: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("é\r\nb\r\n".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        for before in [&b"\xEF\xBB\xBF\xC3\xA9\r\nb\r\n"[..], b"\xE9\r\nb\r\n", &wide] {
            let file = text(before);
            assert_eq!(file.text, "é\r\nb\r\n");
            let after = edit(&file, "é\nb", "é\nc\nd", false).unwrap();
            let after = text(&after.bytes);
            assert_eq!((&*after.text, after.encoding), ("é\r\nc\r\nd\r\n", file.encoding));
        }
        // The other lines of a mixed file stay as they are.
        let mixed = text(b"a\nb\r\nc\r\nd");
        assert_eq!(edit(&mixed, "d", "e", false).unwrap().bytes, b"a\nb\r\nc\r\ne");
        assert_eq!(edit(&mixed, "a\nb", "x", false).unwrap().bytes, b"x\r\nc\r\nd");
        let western = text(b"\x80 \xE9");
        assert_eq!(western.text, "€ é");
        assert_eq!(edit(&western, "é", "è", false).unwrap().bytes, b"\x80 \xE8");
        assert!(edit(&western, "é", "中", false).is_err());
        assert!(decode(b"MZ\0\x01").is_none());
    }

    #[test]
    fn an_edit_must_be_exact_and_alone() {
        let file = text(b"one\ntwo\ntwo\n");
        assert!(edit(&file, "three", "x", false).is_err());
        assert!(edit(&file, "two", "x", false).is_err());
        assert!(edit(&file, "two", "two", true).is_err());
        let done = edit(&file, "two", "x", true).unwrap();
        assert_eq!((done.places, done.line), (2, 2));
        assert_eq!(done.bytes, b"one\nx\nx\n");
    }

    #[test]
    fn a_page_tells_where_to_go_on() {
        let text = "a\nb\nc\n";
        assert_eq!(page(text, 1, 9), "    1\ta\n    2\tb\n    3\tc\n");
        assert!(page(text, 2, 1).ends_with("[lines 2 to 2 of 3: go on with offset 3]"));
        assert!(page(text, 9, 1).contains("only 3 lines"));
    }

    #[test]
    fn files_are_found_searched_and_protected() {
        let folder = std::env::temp_dir().join(format!("nunc-files-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(folder.join("src/deep")).unwrap();
        let folder = real(folder.to_str().unwrap(), Path::new("C:/")).unwrap();
        for (name, content) in [
            (".gitignore", "out.cs\n"),
            ("out.cs", "Needle"),
            ("src/a.cs", "x\n  Needle(1)\n"),
            ("src/deep/b.txt", "Needle"),
            (".env", "Needle=1"),
        ] {
            std::fs::write(folder.join(name), content).unwrap();
        }
        let cancel = CancellationToken::new();
        assert_eq!(find(&folder, &folder, "*.cs", &cancel).unwrap(), "src/a.cs");
        assert_eq!(find(&folder, &folder, "src/*.txt", &cancel).unwrap(), "no file");
        let found = search(&folder, &folder, "Needle", None, &cancel).unwrap();
        assert!(found.starts_with("src/a.cs:2: Needle(1)\nsrc/deep/b.txt:1: Needle\n[1 file"));
        let found = search(&folder.join("src/a.cs"), &folder, "Needle", None, &cancel).unwrap();
        assert_eq!(found, "src/a.cs:2: Needle(1)");
        // What is found is named as the other tools take it, wherever the search began.
        assert_eq!(find(&folder.join("src"), &folder, "*.cs", &cancel).unwrap(), "src/a.cs");
        let found = find(&folder, &folder.join("src/deep"), "*.cs", &cancel).unwrap();
        assert!(Path::new(&found).is_absolute() && found.ends_with("src/a.cs"), "{found}");

        // No way of writing a path hides where it leads.
        let at = |path: &str| real(path, &folder);
        let whole = folder.to_string_lossy();
        let out = at(&format!(r"\\?\{whole}\x/../../other/out.txt")).unwrap();
        assert!(!out.starts_with(&folder), "{}", out.display());
        for git in [r".git.\config", "GIT~1/../.git/x"] {
            assert!(is_git(&at(&format!(r"\\?\{whole}\{git}")).unwrap()), "{git}");
        }
        for key in [r"server.key.", r".env ", r"a\..\.env"] {
            assert!(is_secret(&at(&format!(r"\\?\{whole}\{key}")).unwrap()), "{key}");
        }
        for wrong in [".git::$INDEX_ALLOCATION/config", "a.txt:b", r"\\.\C:\x", r"\\?\Volume{1}\x"]
        {
            assert!(at(wrong).is_err(), "{wrong}");
        }
        // Another computer is not even asked whether the file exists.
        let start = Instant::now();
        let far = at(r"\\nunc-nobody.invalid\s\a\..\x").unwrap();
        assert_eq!(far, Path::new(r"\\nunc-nobody.invalid\s\x"));
        assert!(is_remote(&far) && start.elapsed() < Duration::from_millis(20));

        // Nothing but the file itself is left after a change.
        let path = folder.join("src/a.cs");
        let read = load(&path).unwrap().print;
        save(&path, b"x\n  Needle(1)\n", Some(read)).unwrap();
        assert_eq!(std::fs::read_dir(folder.join("src")).unwrap().count(), 2);

        // Written by someone else since it was read.
        let path = folder.join("src/a.cs");
        let read = load(&path).unwrap().print;
        std::fs::write(&path, "other").unwrap();
        assert!(save(&path, b"mine", Some(read)).is_err());
        assert!(save(&path, b"mine", None).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"other");
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn a_path_is_followed_to_its_real_place() {
        let cwd = Path::new(r"C:\Windows");
        assert_eq!(real("../Windows/new/x.txt", cwd).unwrap(), cwd.join("new").join("x.txt"));
        assert_eq!(real("/c/windows", cwd).unwrap(), cwd);
        assert!(!real("../Windows2", cwd).unwrap().starts_with(cwd));
        for key in [
            ".envrc",
            "prod.env",
            ".env-prod",
            ".npmrc",
            "server.pem.bak",
            "id_ecdsa",
            "secrets.json",
            "service-account-1.json",
            "a.jks",
        ] {
            assert!(is_secret(Path::new(key)), "{key}");
        }
        for other in ["secrets.rs", "environment.ts", ".environment", "keys.rs", ".env.example"] {
            assert!(!is_secret(Path::new(other)), "{other}");
        }
        assert!(is_secret(Path::new("a/.ENV.local")) && !is_secret(Path::new(".env.example")));
        assert!(is_git(Path::new("C:/a/.git/hooks/x")) && !is_git(Path::new("C:/a/.gitignore")));
    }
}
