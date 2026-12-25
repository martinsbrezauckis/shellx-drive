use std::{collections::BTreeMap, fs};

use super::*;
use crate::{
    inspect_local_tree, inspect_remote_paths, LocalIssueKind, LocalTreeInspection, RemoteEntry,
    RemoteEntryKind,
};

/// Names as people give them, in the form that Drive has.
const ORDINARY: &[&str] = &[
    "Līgums ģimenei.docx",
    "Übersicht – Straße.pdf",
    "Привет, мир № 5.txt",
    "ΟΔΥΣΣΕΥΣ και οδός.txt",
    "报告 二〇二六.xlsx",
    "日本語 ガイド.txt",
    "한국어 문서.txt",
    "קובץ חשוב.txt",
    "تقرير نهائي.txt",
    "हिन्दी दस्तावेज़.txt",
    "ไทย.txt",
    "Foto 😀 👩🏽‍🚀 👨‍👩‍👧.jpg",
    "It’s 20 € … 30°.txt",
    "no\u{a0}break.txt",
    "x\u{30c}y.txt",
    "ſhip ẞ ŉ ǆ.txt",
    "می\u{200c}خواهم.txt",
    "𐐀𐐨 𞤀𞤢.txt",
];

const COLON: &str = if cfg!(target_os = "macos") {
    "Windows does not allow : in a name, which Finder shows as /"
} else {
    "Windows does not allow : in a name"
};

fn remote(id: &str, name: &str) -> RemoteEntry {
    RemoteEntry {
        id: id.into(),
        parent_id: None,
        name: name.into(),
        kind: RemoteEntryKind::File,
        revision: 1,
        content_hash: Some(id.into()),
        size_bytes: Some(1),
        trashed: false,
    }
}

fn found(names: &[&str]) -> LocalTreeInspection {
    let folder = tempfile::tempdir().unwrap();
    for name in names {
        fs::write(folder.path().join(name), name).unwrap();
    }
    inspect_local_tree(folder.path()).unwrap()
}

fn same(left: &str, right: &str) -> bool {
    is_same_place(Path::new(left), Path::new(right))
}

#[test]
fn a_name_of_any_script_syncs_in_both_directions() {
    let here = found(ORDINARY);
    assert_eq!(here.issues, []);
    assert_eq!(here.entries.len(), ORDINARY.len());
    for name in ORDINARY {
        assert_eq!(composed(name), *name);
        let is_listed = |entry: &crate::LocalEntry| entry.relative_path == Path::new(name);
        assert!(here.entries.iter().any(is_listed), "{name}");
    }
    let rows = ORDINARY.iter().map(|name| remote(name, name));
    let there = inspect_remote_paths(&rows.collect::<Vec<_>>(), None).unwrap();
    assert_eq!(there.issues, []);
    let paths = ORDINARY.iter().map(|name| (name.to_string(), name.into()));
    assert_eq!(there.paths, paths.collect::<BTreeMap<_, PathBuf>>());
}

#[test]
fn a_name_that_not_every_system_can_have_says_why() {
    let long = "ж".repeat(128);
    for (name, reason) in [
        ("a:b.txt", COLON),
        (
            "What? \"This\" or that?",
            "Windows does not allow ? \" in a name",
        ),
        (
            "a\nb",
            "its name has a line break, which Windows does not allow",
        ),
        ("a\tb", "its name has a tab, which Windows does not allow"),
        (
            "a\u{85}b",
            "its name has an invisible control character, which Windows does not allow",
        ),
        (
            "draft ",
            "its name ends with a space, which Windows does not allow",
        ),
        (
            "etc.",
            "its name ends with a dot, which Windows does not allow",
        ),
        // Drive cuts these off, see `validate_file_name` in the server.
        (
            " first.txt",
            "its name begins or ends with a space, which Drive does not keep",
        ),
        (
            "\u{3000}.txt",
            "its name begins or ends with a space, which Drive does not keep",
        ),
        (
            "end\u{a0}",
            "its name begins or ends with a space, which Drive does not keep",
        ),
        ("Aux.old.txt", "Aux is a name that Windows keeps for itself"),
        ("com¹", "com¹ is a name that Windows keeps for itself"),
        (&long, "its name is too long"),
    ] {
        assert_eq!(why_not(name).as_deref(), Some(reason), "{name:?}");
        // To Windows the first letter is a disk then, so no path there has such a name.
        if name == "a:b.txt" && cfg!(target_os = "windows") {
            continue;
        }
        let error = DesktopError::from(validate_local_relative(Path::new(name)).unwrap_err());
        assert_eq!(
            error.to_string(),
            format!("unsafe local path: “{name}”: {reason}")
        );
        assert!(
            !error.for_person().starts_with("This did not work"),
            "{}",
            error.for_person()
        );
        // The disks here refuse it themselves.
        if name == long || cfg!(target_os = "windows") {
            continue;
        }
        let here = found(&[name]);
        assert_eq!(here.entries, []);
        assert_eq!(
            (here.issues[0].kind, &*here.issues[0].reason),
            (LocalIssueKind::Name, reason)
        );
        // The name itself is no part of its content.
        assert_eq!(here.issues[0].size_bytes, Some(name.len() as u64));
        assert!(here.issues[0].content_hash.is_some());
    }
    for name in [
        &*"ж".repeat(127),
        "COM0",
        "COM10",
        "AUXILIARY",
        "a.b c",
        "~",
        "%",
        "COM",
    ] {
        assert_eq!(why_not(name), None, "{name}");
    }
}

/// Such a name comes from Linux, for example out of an old archive.
#[cfg(target_os = "linux")]
#[test]
fn a_name_that_is_no_text_is_a_question_that_can_be_saved() {
    use std::os::unix::ffi::OsStrExt;
    let folder = tempfile::tempdir().unwrap();
    let name = OsStr::from_bytes(b"R\xe9sum\xe9.txt");
    fs::write(folder.path().join(name), "a").unwrap();
    let here = inspect_local_tree(folder.path()).unwrap();
    assert_eq!(here.entries, []);
    let [issue] = &*here.issues else {
        panic!("{here:?}");
    };
    assert_eq!(issue.kind, LocalIssueKind::Name);
    assert_eq!(issue.path, Path::new("R\u{fffd}sum\u{fffd}.txt"));
    serde_json::to_string(&issue.path).unwrap();
}

/// What the disks did with every letter that has another case or form, see the head of
/// each file. A group of names that a disk takes for one has one key.
#[test]
fn every_pair_that_a_disk_takes_for_one_has_one_key() {
    let text = |name: &str| {
        let codes = name.split_whitespace();
        let letters = codes.map(|code| u32::from_str_radix(code, 16).unwrap());
        letters
            .map(|code| char::from_u32(code).unwrap())
            .collect::<String>()
    };
    for (system, groups) in [
        ("windows", include_str!("one_name/windows.txt")),
        ("macos", include_str!("one_name/macos.txt")),
        ("linux", include_str!("one_name/linux_ignoring_case.txt")),
    ] {
        let groups = groups.lines().filter(|line| !line.starts_with('#'));
        let mut wrong = Vec::new();
        for group in groups.clone() {
            let names = group.split(';').map(|name| format!("x{}y", text(name)));
            let names = names.collect::<Vec<_>>();
            let differ = names.iter().filter(|name| !same(name, &names[0]));
            wrong.extend(differ.map(|name| format!("{system}: {:?} {name:?}", names[0])));
        }
        assert!(groups.count() > 900);
        assert_eq!(wrong, Vec::<String>::new());
    }
}

#[test]
fn names_that_a_person_can_tell_apart_stay_two() {
    for (one, other) in [
        ("a", "ā"),
        ("e", "é"),
        ("и", "й"),
        // Turkish: no disk takes these for one.
        ("kadın", "kadin"),
        ("İ", "i"),
        ("ο", "o"),
        ("は", "ば"),
        ("ア", "ｱ"),
        ("1", "①"),
        ("a b", "a\u{a0}b"),
    ] {
        assert!(!same(one, other), "{one} {other}");
    }
    for (one, other) in [
        ("ΟΔΟΣ", "οδός".replace('ό', "ο").as_str()),
        ("Straße", "STRASSE"),
        ("STRAẞE", "Straße"),
        ("ģ", "g\u{327}"),
        ("Ģ", "g\u{327}"),
        ("\u{1e69}", "S\u{307}\u{323}"),
        ("👩\u{200d}🚀", "👩🚀"),
    ] {
        assert!(same(one, other), "{one} {other}");
    }
}

#[test]
fn one_path_in_two_spellings_is_the_same_place() {
    let spellings = ["a/sub", "a//sub", "a/./sub", "a/sub/", "A/Sub", "./a/sub"];
    #[cfg(target_os = "windows")]
    let spellings = spellings.into_iter().chain(["a\\sub", "A\\SUB\\"]);
    for spelling in spellings {
        assert!(same("a/sub", spelling), "{spelling}");
    }
    for other in ["a", "a/sub/b", "a sub", "sub/a"] {
        assert!(!same("a/sub", other), "{other}");
    }
    assert!(place_key(Path::new("ģ/a b")).starts_with(&place_key(Path::new("Ģ"))));
    assert!(!place_key(Path::new("ab/c")).starts_with(&place_key(Path::new("a"))));
}

/// macOS has it often: Finder and TextEdit write a letter and its accent as two signs.
#[test]
fn a_name_in_parts_is_the_composed_one_where_the_disk_says_so() {
    let (whole, parts) = ("Līgums ģimenei.txt", "Li\u{304}gums g\u{327}imenei.txt");
    let folder = tempfile::tempdir().unwrap();
    let (path, inside) = (folder.path().join(parts), folder.path().join("U\u{308}ber"));
    fs::create_dir(&inside).unwrap();
    fs::write(inside.join(parts), "a").unwrap();
    fs::write(&path, "a").unwrap();
    let is_one = folder.path().join(whole).exists();
    assert_eq!(is_one, cfg!(target_os = "macos"));
    let here = inspect_local_tree(folder.path()).unwrap();
    if is_one {
        let paths = here
            .entries
            .iter()
            .map(|entry| entry.relative_path.as_path());
        let within = Path::new("Über").join(whole);
        assert_eq!(
            paths.collect::<Vec<_>>(),
            [Path::new(whole), Path::new("Über"), &within]
        );
        assert_eq!(here.issues, []);
    } else {
        assert_eq!(here.entries, []);
        let issues = here
            .issues
            .iter()
            .map(|issue| (issue.path.to_str().unwrap(), &*issue.reason));
        let reasons = [
            (
                parts,
                "ī ģ in its name is stored in an unusual form, although it looks right",
            ),
            (
                "U\u{308}ber",
                "Ü in its name is stored in an unusual form, although it looks right",
            ),
        ];
        assert_eq!(issues.collect::<Vec<_>>(), reasons);
    }
    // In Drive it can be there from the browser of a Mac.
    let there = inspect_remote_paths(&[remote("a", parts)], None).unwrap();
    assert_eq!(there.issues, []);
    assert_eq!(there.paths["a"], Path::new(whole));
    let both = [remote("a", parts), remote("b", whole)];
    assert_eq!(inspect_remote_paths(&both, None).unwrap().issues.len(), 2);
}

/// A file that only changes its case is not in its own way, whatever form the disk
/// lists it in.
#[test]
fn a_file_is_not_in_its_own_way() {
    let names = || ["g\u{327}.txt", "other.txt"].map(OsString::from);
    let (from, to) = (Path::new("docs/ģ.txt"), Path::new("docs/Ģ.txt"));
    assert_eq!(name_in_the_way(names(), to, Some(from)), None);
    assert_eq!(name_in_the_way(names(), to, None).as_deref(), Some(from));
    let elsewhere = Path::new("ģ.txt");
    assert_eq!(
        name_in_the_way(names(), to, Some(elsewhere)).as_deref(),
        Some(from)
    );
    assert_eq!(
        name_in_the_way(names(), Path::new("docs/new.txt"), None),
        None
    );
}
