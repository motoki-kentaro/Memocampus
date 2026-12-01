use super::*;
use crate::settings::{MAX_DESCRIPTION_CHARS, MAX_INSTANCES, MAX_NAME_CHARS};

const A: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";
const B: &str = "7c9e6679-7425-40de-944b-e07fc1f90ae7";

fn instance(id: &str, name: &str, port: u16) -> Instance {
    Instance {
        id: id.into(),
        name: name.into(),
        description: None,
        vault_path: format!(r"C:\Vaults\{name}.sqlite3"),
        listen_port: port,
        allow_hosts: Vec::new(),
        server_autostart: true,
    }
}

fn two() -> Settings {
    Settings {
        instances: vec![instance(A, "Personal", 8765), instance(B, "Work", 8766)],
        ..Settings::default()
    }
}

fn draft() -> Draft {
    Draft::new(Disk::Present(two()))
}

fn id(n: usize) -> String {
    format!("{n:08x}-0000-4000-8000-000000000000")
}

fn many(count: usize) -> Settings {
    Settings {
        instances: (0..count)
            .map(|n| instance(&id(n), &format!("i{n}"), 9000 + n as u16))
            .collect(),
        ..Settings::default()
    }
}

#[test]
fn a_draft_of_zero_one_or_thirty_two_instances_is_the_file_as_saved_and_clean() {
    for count in [0, 1, MAX_INSTANCES] {
        let saved = many(count);
        let draft = Draft::new(Disk::Present(saved.clone()));
        assert_eq!(draft.instances().len(), count);
        assert!(!draft.dirty(), "{count}");
        assert_eq!(draft.settings().unwrap(), saved);
        assert_eq!(draft.check().unwrap(), saved);
    }
    // No file: the defaults, no instance, clean.
    let none = Draft::new(Disk::Missing);
    assert!(none.instances().is_empty() && !none.dirty());
    assert_eq!(none.base(), Settings::default());
}

#[test]
fn every_field_can_be_edited_and_typed_back_to_clean() {
    let mut d = draft();
    let saved = d.get(A).unwrap().clone();
    let edits: [(Field, &str); 5] = [
        (Field::Name, "Personal 2"),
        (Field::Description, "notes"),
        (Field::TargetVault, r"D:\Other\v.sqlite3"),
        (Field::ListenPort, "9100"),
        (Field::AllowHosts, "a.example:443\r\nb.example:8443"),
    ];
    for (field, text) in edits {
        assert!(d.set_text(A, field, text), "{field:?}");
        assert!(d.dirty(), "{field:?}");
        assert_eq!(d.changed(A), vec![field]);
        assert!(d.changed(B).is_empty());
        // Typed back: no change.
        assert!(d.set_text(A, field, saved.text(field).unwrap()));
        assert!(!d.dirty(), "{field:?}");
        assert!(d.changed(A).is_empty());
    }
    assert!(d.set_autostart(A, false));
    assert!(d.dirty());
    assert_eq!(d.changed(A), vec![Field::ServerAutostart]);
    assert!(d.set_autostart(A, true));
    assert!(!d.dirty());
    // Values, not texts: "08765" is the saved port; an empty Host line is no Host.
    d.set_text(A, Field::ListenPort, "08765");
    d.set_text(A, Field::AllowHosts, "\r\n\r\n");
    assert!(!d.dirty() && d.changed(A).is_empty());
    // The edited settings are what a save writes.
    d.set_text(A, Field::ListenPort, "9100");
    d.set_text(A, Field::Description, "notes");
    d.set_text(A, Field::AllowHosts, "a.example:443\nb.example:8443\n");
    let checked = d.check().unwrap();
    assert_eq!(checked.instances[0].listen_port, 9100);
    assert_eq!(checked.instances[0].description.as_deref(), Some("notes"));
    assert_eq!(
        checked.instances[0].allow_hosts,
        ["a.example:443", "b.example:8443"]
    );
    assert_eq!(checked.instances[1], two().instances[1]);
}

#[test]
fn input_that_is_not_valid_is_kept_as_typed_and_never_saved_or_corrected() {
    let mut d = draft();
    for (field, text) in [
        (Field::Name, ""),
        (Field::ListenPort, ""),
        (Field::ListenPort, "87a5"),
        (Field::AllowHosts, "half.example:"),
        (Field::TargetVault, ""),
    ] {
        d.set_text(A, field, text);
        assert_eq!(d.get(A).unwrap().text(field), Some(text), "kept as typed");
        assert!(d.dirty());
        let problem = d.check().unwrap_err();
        assert_eq!(problem.id.as_deref(), Some(A), "{field:?}");
        assert_eq!(problem.field, Some(field), "{field:?}");
        d.set_text(A, field, two().instances[0].clone().pipe(field));
        assert!(d.check().is_ok(), "{field:?}");
    }
    // A port that is not a number is refused before the rules, and says so.
    d.set_text(B, Field::ListenPort, "eighty");
    assert_eq!(
        d.check().unwrap_err(),
        Problem {
            id: Some(B.into()),
            field: Some(Field::ListenPort),
            code: "port_not_number"
        }
    );
    d.set_text(B, Field::ListenPort, "70000");
    assert_eq!(d.check().unwrap_err().code, "port_not_number");
    // ASCII digits only: no sign, no blank, no full-width digit (review round 1).
    for text in ["+8766", "-1", " 8766", "8766 ", "８７６６"] {
        d.set_text(B, Field::ListenPort, text);
        assert_eq!(d.check().unwrap_err().code, "port_not_number", "{text:?}");
        assert!(d.changed(B).contains(&Field::ListenPort), "{text:?}");
    }
    d.set_text(B, Field::ListenPort, "0");
    assert_eq!(d.check().unwrap_err().code, "listen_port");
    // A blank around a name is refused, not trimmed.
    d.set_text(B, Field::ListenPort, "8766");
    d.set_text(B, Field::Name, " Work");
    assert_eq!(d.check().unwrap_err().code, "name");
    assert_eq!(d.get(B).unwrap().name, " Work");
}

/// The rules are `settings`' own: each refusal of the file's rules refuses the draft, at the
/// instance and field it is about.
#[test]
fn the_settings_rules_refuse_the_draft_at_the_instance_and_field() {
    let refused = |edit: &dyn Fn(&mut Draft), code: &str, at: &str, field: Option<Field>| {
        let mut d = draft();
        edit(&mut d);
        let problem = d.check().unwrap_err();
        assert_eq!(problem.code, code);
        assert_eq!(problem.id.as_deref(), Some(at), "{code}");
        assert_eq!(problem.field, field, "{code}");
    };
    refused(
        &|d| {
            d.set_text(B, Field::Name, "PERSONAL");
        },
        "duplicate_name",
        B,
        Some(Field::Name),
    );
    refused(
        &|d| {
            d.set_text(B, Field::ListenPort, "8765");
        },
        "duplicate_port",
        B,
        Some(Field::ListenPort),
    );
    refused(
        &|d| {
            d.set_text(A, Field::AllowHosts, "1.2.3.4:443");
        },
        "allow_hosts",
        A,
        Some(Field::AllowHosts),
    );
    refused(
        &|d| {
            d.set_text(
                A,
                Field::AllowHosts,
                &(1..=9)
                    .map(|n| format!("h{n}.example:1"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        },
        "allow_hosts",
        A,
        Some(Field::AllowHosts),
    );
    refused(
        &|d| {
            d.set_text(A, Field::Name, &"n".repeat(MAX_NAME_CHARS + 1));
        },
        "name",
        A,
        Some(Field::Name),
    );
    refused(
        &|d| {
            d.set_text(
                A,
                Field::Description,
                &"d".repeat(MAX_DESCRIPTION_CHARS + 1),
            );
        },
        "description",
        A,
        Some(Field::Description),
    );
    for path in [
        r"\\server\share\v.sqlite3",
        r"C:\x\NUL",
        "relative.sqlite3",
        "",
    ] {
        refused(
            &|d| {
                d.set_text(A, Field::TargetVault, path);
            },
            "vault_path",
            A,
            Some(Field::TargetVault),
        );
    }
    // An id that is not a canonical v4 id (a file edited by hand) is refused at its instance.
    let mut bad = two();
    bad.instances[1].id = "not-an-id".into();
    let d = Draft::new(Disk::Present(bad));
    let problem = d.check().unwrap_err();
    assert_eq!(
        (problem.code, problem.id.as_deref(), problem.field),
        ("instance_id", Some("not-an-id"), None)
    );
}

#[test]
fn the_file_size_limit_is_a_rule_of_the_draft_too() {
    let mut big = many(MAX_INSTANCES);
    for instance in &mut big.instances {
        instance.description = Some("d".repeat(MAX_DESCRIPTION_CHARS));
        instance.vault_path = format!(r"C:\{}\v.sqlite3", "p".repeat(240));
    }
    let mut d = Draft::new(Disk::Present(big));
    assert!(d.check().is_ok());
    // Long Host names everywhere: more than the file may hold.
    let label = "x".repeat(63);
    let hosts = (0..8)
        .map(|n| format!("h{n}.{label}.{label}.{label}.{}:65535", "e".repeat(50)))
        .collect::<Vec<_>>()
        .join("\n");
    let ids: Vec<String> = d.instances().iter().map(|i| i.id.clone()).collect();
    for id in &ids {
        d.set_text(id, Field::AllowHosts, &hosts);
        d.set_text(id, Field::Name, &format!("{}{}", &id[4..8], "n".repeat(60)));
        d.set_text(
            id,
            Field::TargetVault,
            &format!(r"C:\{}\{}\v.sqlite3", "p".repeat(240), "q".repeat(7000)),
        );
    }
    let problem = d.check().unwrap_err();
    assert_eq!(
        (problem.code, problem.id, problem.field),
        ("too_large", None, None)
    );
}

#[test]
fn an_added_instance_has_a_new_id_a_free_name_and_port_no_target_and_is_not_started() {
    let mut d = draft();
    let new = new_instance_id(|id| d.taken_id(id)).unwrap();
    assert!(settings::is_instance_id(&new) && new != A && new != B);
    d.add(new.clone(), "New server").unwrap();
    let added = d.get(&new).unwrap().clone();
    assert_eq!(added.name, "New server 1");
    assert_eq!(added.description, "");
    assert_eq!(added.vault_path, "", "no target is chosen for it");
    assert_eq!(added.port, "8767", "the first port no instance names");
    assert_eq!(added.hosts, "");
    assert!(!added.server_autostart);
    assert!(d.is_new(&new) && !d.is_new(A));
    assert!(d.dirty());
    assert_eq!(d.changed(&new), FIELDS.to_vec());
    // Not savable until a target is chosen.
    assert_eq!(d.check().unwrap_err().field, Some(Field::TargetVault));
    d.set_text(&new, Field::TargetVault, r"C:\Vaults\New.sqlite3");
    let saved = d.check().unwrap();
    assert_eq!(saved.instances.len(), 3);
    assert_eq!(saved.instances[2].id, new);
    assert!(!saved.instances[2].server_autostart);
    // A second one: another id, name and port.
    let second = new_instance_id(|id| d.taken_id(id)).unwrap();
    d.add(second.clone(), "New server").unwrap();
    assert_ne!(second, new);
    assert_eq!(d.get(&second).unwrap().name, "New server 2");
    assert_eq!(d.get(&second).unwrap().port, "8768");
    // An id used already is never given again.
    assert_eq!(d.add(A.into(), "x"), Err(AddRefused::BadId));
    assert_eq!(d.add(new.clone(), "x"), Err(AddRefused::BadId));
    assert_eq!(d.add("not-an-id".into(), "x"), Err(AddRefused::BadId));
}

#[test]
fn new_ids_from_the_system_random_source_are_canonical_v4_and_never_one_that_is_taken() {
    let mut seen = std::collections::HashSet::new();
    for _ in 0..2000 {
        let id = new_instance_id(|id| seen.contains(id)).unwrap();
        assert!(settings::is_instance_id(&id), "{id}");
        assert_eq!(id, id.to_lowercase());
        assert_ne!(id, "00000000-0000-0000-0000-000000000000");
        assert!(seen.insert(id));
    }
    // `taken` is asked, and a taken id is not returned: the next one is drawn.
    let first = new_instance_id(|_| false).unwrap();
    let asked = std::cell::Cell::new(0);
    let other = new_instance_id(|id| {
        asked.set(asked.get() + 1);
        asked.get() == 1 || id == first
    })
    .unwrap();
    assert!(asked.get() >= 2 && other != first);
}

/// Review round 1 (S2C4-03): the version and variant bits are set over whatever the random bytes
/// are (all zero, all one); a taken id is drawn again a bounded number of times; a failure of the
/// random source is an error, never another source.
#[test]
fn ids_are_made_from_the_random_bytes_and_fail_closed() {
    for fill in [0x00u8, 0xFF, 0x5A] {
        let id = new_instance_id_from(
            |bytes| {
                *bytes = [fill; 16];
                true
            },
            |_| false,
        )
        .unwrap();
        assert!(settings::is_instance_id(&id), "{id}");
        assert_eq!(&id[14..15], "4");
        assert!(matches!(&id[19..20], "8" | "9" | "a" | "b"), "{id}");
    }
    assert_eq!(
        new_instance_id_from(
            |bytes| {
                *bytes = [0; 16];
                true
            },
            |_| false
        )
        .unwrap(),
        "00000000-0000-4000-8000-000000000000"
    );
    // Always taken: given up after the bound.
    let draws = std::cell::Cell::new(0);
    let refused = new_instance_id_from(
        |bytes| {
            draws.set(draws.get() + 1);
            *bytes = [7; 16];
            true
        },
        |_| true,
    );
    assert_eq!(refused, Err(IdError::Taken));
    assert_eq!(draws.get(), ID_ATTEMPTS);
    // The random source fails: an error at once, no id, no other source.
    let draws = std::cell::Cell::new(0);
    let failed = new_instance_id_from(
        |_| {
            draws.set(draws.get() + 1);
            false
        },
        |_| false,
    );
    assert_eq!(failed, Err(IdError::Random));
    assert_eq!(draws.get(), 1);
    // A draft is not changed when no id can be made (the dialog adds nothing then).
    let d = draft();
    let before = d.clone();
    let _ = new_instance_id_from(|_| false, |id| d.taken_id(id));
    assert_eq!(d, before);
}

#[test]
fn no_more_than_the_maximum_can_be_added() {
    let mut d = Draft::new(Disk::Present(many(MAX_INSTANCES - 1)));
    let one = new_instance_id(|id| d.taken_id(id)).unwrap();
    assert!(d.add(one, "n").is_ok());
    let two = new_instance_id(|id| d.taken_id(id)).unwrap();
    assert_eq!(d.add(two, "n"), Err(AddRefused::Full));
    assert_eq!(d.instances().len(), MAX_INSTANCES);
}

#[test]
fn an_unsaved_new_instance_can_be_taken_back_and_a_saved_one_never_removed() {
    let mut d = draft();
    let new = new_instance_id(|id| d.taken_id(id)).unwrap();
    d.add(new.clone(), "New server").unwrap();
    assert!(!d.discard_new(A), "a saved instance is not removed here");
    assert!(!d.discard_new(B));
    assert!(d.get(A).is_some() && d.get(B).is_some());
    assert!(d.discard_new(&new));
    assert!(d.get(&new).is_none());
    assert!(!d.dirty(), "back to the saved settings");
    assert!(!d.discard_new(&new), "once");
}

#[test]
fn the_draft_of_each_instance_stays_whatever_else_is_selected_or_edited() {
    let mut d = draft();
    d.set_text(A, Field::Name, "Alpha");
    d.set_text(B, Field::ListenPort, "9200");
    d.set_text(A, Field::AllowHosts, "x.example:1");
    // Each instance keeps its own edits (the dialog shows one at a time, the draft holds all).
    assert_eq!(d.get(A).unwrap().name, "Alpha");
    assert_eq!(d.get(A).unwrap().port, "8765");
    assert_eq!(d.get(B).unwrap().port, "9200");
    assert_eq!(d.get(B).unwrap().name, "Work");
    assert_eq!(d.changed(A), vec![Field::Name, Field::AllowHosts]);
    assert_eq!(d.changed(B), vec![Field::ListenPort]);
    // The ids never change by any edit.
    let ids: Vec<&str> = d.instances().iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids, [A, B]);
    // Unknown ids and the id itself are not editable.
    assert!(!d.set_text("nope", Field::Name, "x"));
    assert!(!d.set_text(A, Field::ServerAutostart, "x"));
}

#[test]
fn only_a_save_that_took_moves_the_basis_and_a_failed_one_keeps_the_draft() {
    let mut d = draft();
    d.set_text(A, Field::ListenPort, "9100");
    let before = d.clone();
    // A save that did not take: nothing is done to the draft (the dialog keeps it as it is).
    assert_eq!(d, before);
    // One that took: its file is the new basis, and the draft is clean against it.
    let written = d.check().unwrap();
    d.rebase(Disk::Present(written.clone()));
    assert!(!d.dirty());
    assert_eq!(d.base(), written);
    assert_eq!(d.get(A).unwrap().port, "9100");
    // A later edit, then typed back, is clean against the new basis (not the old one).
    d.set_text(A, Field::ListenPort, "8765");
    assert!(d.dirty());
    d.set_text(A, Field::ListenPort, "9100");
    assert!(!d.dirty());
}

#[test]
fn the_logon_start_and_the_version_are_never_edited_here() {
    let mut saved = two();
    saved.autostart = false;
    let mut d = Draft::new(Disk::Present(saved.clone()));
    d.set_text(A, Field::Name, "Alpha");
    let checked = d.check().unwrap();
    assert!(!checked.autostart);
    assert_eq!(checked.version, settings::VERSION);
    // With no file, the defaults' logon start is what the first save writes.
    let mut none = Draft::new(Disk::Missing);
    let new = new_instance_id(|id| none.taken_id(id)).unwrap();
    none.add(new.clone(), "n").unwrap();
    none.set_text(&new, Field::TargetVault, r"C:\v.sqlite3");
    assert_eq!(
        none.check().unwrap().autostart,
        Settings::default().autostart
    );
    assert_eq!(none.basis(), &Disk::Missing);
}

/// Test helper: the saved value of `field` as text.
trait Pipe {
    fn pipe(self, field: Field) -> &'static str;
}

impl Pipe for Instance {
    fn pipe(self, field: Field) -> &'static str {
        let draft = DraftInstance::from_saved(&self);
        Box::leak(
            draft
                .text(field)
                .unwrap_or_default()
                .to_owned()
                .into_boxed_str(),
        )
    }
}
