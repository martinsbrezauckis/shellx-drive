use super::*;

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap()
}

/// A second start finds the running app under this name.
#[test]
fn the_app_is_on_the_bus_under_its_identifier() {
    let app = json(include_str!("../../../../tauri.conf.json"));
    let linux = json(include_str!("../../../../tauri.linux.conf.json"));
    assert_eq!(app["identifier"], APP_ID);
    assert_eq!(linux["app"]["enableGTKAppId"], true);
    assert_eq!(APP_PATH, format!("/{}", APP_ID.replace('.', "/")));
}

#[test]
fn only_a_clear_yes_is_a_place_for_the_icon() {
    let answer = |value: Variant| Variant::tuple_from_iter([Variant::from_variant(&value)]);
    assert!(says_yes(&answer(true.to_variant())));
    assert!(!says_yes(&answer(false.to_variant())));
    assert!(!says_yes(&answer("true".to_variant())));
    assert!(!says_yes(&().to_variant()));
    assert!(!says_yes(&true.to_variant()));
}
