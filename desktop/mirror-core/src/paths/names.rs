//! Which names can be synced, and when two of them are the same on Windows and macOS.

use icu_normalizer::{ComposingNormalizerBorrowed, DecomposingNormalizerBorrowed};
use icu_properties::{props::DefaultIgnorableCodePoint, CodePointSetData};

use super::*;

pub(super) const MAX_WINDOWS_PATH_CHARS: usize = 240;
const MAX_WINDOWS_COMPONENT_CHARS: usize = 255;
/// Of Drive and of the usual disks on macOS and Linux. A letter of another script than
/// Latin has two or three bytes, an emoji four and more.
const MAX_NAME_BYTES: usize = 255;
const FORBIDDEN: &str = "<>:\"/\\|?*";
pub(super) const TOO_LONG_TOGETHER: &str =
    "its name and those of its folders are too long together";
pub(super) const MAX_PATH_DEPTH: usize = 128;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PathIssue {
    pub path: PathBuf,
    pub reason: String,
}

impl From<PathIssue> for DesktopError {
    fn from(issue: PathIssue) -> Self {
        let (path, reason) = (issue.path.display(), issue.reason);
        Self::UnsafePath(format!("\u{201c}{path}\u{201d}: {reason}"))
    }
}

/// Drive refuses hidden names, and an Office owner file exists only while its
/// document is open. Such an item, and everything below such a folder, stays
/// where it is on both sides: it is never planned, compared or deleted.
pub(crate) fn is_unsynced_path(relative: &Path) -> bool {
    relative.components().any(|component| {
        let name = component.as_os_str().to_string_lossy();
        name.starts_with('.') || name.starts_with("~$")
    })
}

/// Whether everything on this path can be on Windows, macOS and Linux and in Drive. A
/// name is never silently rewritten: one that cannot be used becomes a question instead
/// of a surprising copy.
pub fn validate_local_relative(path: &Path) -> std::result::Result<(), PathIssue> {
    let refused = |reason| {
        Err(PathIssue {
            path: path.to_path_buf(),
            reason,
        })
    };
    let depth = path.components().count();
    if depth == 0 || depth > MAX_PATH_DEPTH {
        return refused(format!("path depth must be between 1 and {MAX_PATH_DEPTH}"));
    }
    for component in path.components() {
        let Component::Normal(name) = component else {
            return refused("path must be a relative normal path".to_string());
        };
        let Some(name) = name.to_str() else {
            return refused("part of its name is damaged and is no text".to_string());
        };
        if let Some(reason) = why_not(name) {
            return refused(reason);
        }
    }
    // Every part is text, so nothing is lost here.
    if path.to_string_lossy().encode_utf16().count() > MAX_WINDOWS_PATH_CHARS {
        return refused(TOO_LONG_TOGETHER.to_string());
    }
    Ok(())
}

/// Why this name cannot be used, or nothing. It says which character or word it is
/// about, so that a person finds it. The script of a name never matters. No quotation
/// marks here: in a technical text they stand around names only.
pub(super) fn why_not(name: &str) -> Option<String> {
    let mut forbidden = Vec::new();
    for character in name.chars().filter(|one| FORBIDDEN.contains(*one)) {
        if !forbidden.contains(&character.to_string()) {
            forbidden.push(character.to_string());
        }
    }
    if !forbidden.is_empty() {
        let forbidden = forbidden.join(" ");
        // Who types a / there gets this one on the disk.
        let finder = match cfg!(target_os = "macos") && forbidden.contains(':') {
            true => ", which Finder shows as /",
            false => "",
        };
        return Some(format!(
            "Windows does not allow {forbidden} in a name{finder}"
        ));
    }
    if let Some(control) = name.chars().find(|character| character.is_control()) {
        let what = match control {
            '\n' | '\r' => "a line break",
            '\t' => "a tab",
            _ => "an invisible control character",
        };
        return Some(format!("its name has {what}, which Windows does not allow"));
    }
    if name.is_empty() || name.ends_with([' ', '.']) {
        let end = if name.ends_with('.') { "dot" } else { "space" };
        return Some(format!(
            "its name ends with a {end}, which Windows does not allow"
        ));
    }
    // Drive cuts white space of every kind off, and then it is another name.
    if name.trim() != name {
        return Some("its name begins or ends with a space, which Drive does not keep".to_string());
    }
    if name.encode_utf16().count() > MAX_WINDOWS_COMPONENT_CHARS || name.len() > MAX_NAME_BYTES {
        return Some("its name is too long".to_string());
    }
    let stem = name.split('.').next().unwrap_or_default();
    let device = stem.to_ascii_uppercase();
    let numbered = ["COM", "LPT"]
        .iter()
        .find_map(|kind| device.strip_prefix(kind));
    let numbers = [
        "1", "2", "3", "4", "5", "6", "7", "8", "9", "\u{b9}", "\u{b2}", "\u{b3}",
    ];
    if matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || numbered.is_some_and(|number| numbers.contains(&number))
    {
        return Some(format!("{stem} is a name that Windows keeps for itself"));
    }
    None
}

/// Whether this disk does not take a name that others do. macOS knows only the letters and
/// emoji that are as old as itself, and some encrypted folders on Linux take only short
/// names.
pub(crate) fn is_refused_name(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::EILSEQ) {
        return true;
    }
    error.kind() == std::io::ErrorKind::InvalidFilename
}

/// The name in the form that Drive has, and everything here with it: a letter and its
/// accent are one sign where Unicode has one for both. A program can also write them as
/// two, and nobody sees the difference.
pub fn composed(name: &str) -> std::borrow::Cow<'_, str> {
    ComposingNormalizerBorrowed::new_nfc().normalize(name)
}

/// One text for all names that Windows, macOS or Linux takes for the same one, although
/// they are not equal: they differ in upper and lower case, in their form, see
/// `composed`, or in signs that nobody can see. The systems do not agree with each other, so this joins what any of them
/// joins. Too much is only a question too many; too little is two items for one place.
/// `every_pair_that_a_disk_takes_for_one_has_one_key` proves it with what the disks did.
fn key(name: &str) -> String {
    if name.is_ascii() {
        return name.to_ascii_lowercase();
    }
    let apart = DecomposingNormalizerBorrowed::new_nfd();
    let invisible = CodePointSetData::new::<DefaultIgnorableCodePoint>();
    // Three times, because not every letter comes back from its other case: the small
    // sharp s has SS as its upper case, the capital one has the small one as its lower.
    let lower = |letter: char| letter.to_lowercase();
    let fold = |letter: char| lower(letter).flat_map(char::to_uppercase).flat_map(lower);
    let mut folded = String::with_capacity(name.len());
    for letter in apart.normalize(name).chars() {
        match letter {
            // The Turkish i without a dot has the ordinary I as its upper case, but
            // no system takes it for an i.
            '\u{131}' => folded.push(letter),
            letter if invisible.contains(letter) => {}
            letter => folded.extend(fold(letter)),
        }
    }
    apart.normalize(&folded).into_owned()
}

/// The same for a path, name by name. So two spellings of a path that are equal as a
/// `Path`, such as `a/b` and `a\b` on Windows, are equal here. It takes a moment for
/// other letters than ASCII, so whoever compares many paths keeps it, see `Name`.
pub fn place_key(path: &Path) -> Vec<String> {
    let names = path.components().filter(|part| *part != Component::CurDir);
    let names = names.map(|name| key(&name.as_os_str().to_string_lossy()));
    names.collect()
}

/// Whether both would be one item on some system, see `key`.
pub fn is_same_place(left: &Path, right: &Path) -> bool {
    left == right || place_key(left) == place_key(right)
}

/// Which of the `names` in a folder has the name of `place`, other than the item
/// `except`, which moves there. All in the composed form, as the scan gives them: macOS
/// lists a name as it was written.
pub fn name_in_the_way(
    names: impl IntoIterator<Item = OsString>,
    place: &Path,
    except: Option<&Path>,
) -> Option<PathBuf> {
    let except = except.filter(|item| item.parent() == place.parent());
    let except = except.and_then(Path::file_name);
    let places = names.into_iter().map(|name| match name.to_str() {
        Some(name) => place.with_file_name(&*composed(name)),
        None => place.with_file_name(name),
    });
    let mut others = places.filter(|other| other.file_name() != except);
    others.find(|other| is_same_place(other, place))
}

#[cfg(test)]
#[path = "names_tests.rs"]
mod tests;
