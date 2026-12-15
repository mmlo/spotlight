use spotlight::history_bridge::{self, BridgeResult};

#[test]
#[ignore = "run with a throwaway Chrome for Testing profile via tests/chromium-smoke.mjs"]
fn open_chromium_profile_returns_current_visit() {
    assert_eq!(
        std::env::var("SPOTLIGHT_CFT_FIXTURE").as_deref(),
        Ok("synthetic")
    );
    let result = history_bridge::search(
        "google-chrome-for-testing.desktop",
        "demo.test",
        0,
        8,
        || false,
    );
    let BridgeResult::Page { entries, limited } = result else {
        panic!("the test Chromium profile did not connect");
    };
    assert!(!limited);
    let urls: Vec<_> = entries
        .iter()
        .map(|entry| url::Url::parse(&entry.url).unwrap())
        .collect();
    assert_eq!(urls.len(), 2);
    assert_eq!(urls[0].path(), "/new");
    assert_eq!(urls[1].path(), "/old");
    assert!(urls.iter().all(|url| url.host_str() == Some("demo.test")));
    assert!(entries
        .iter()
        .all(|entry| entry.last_visit_unix_seconds.is_some()));
}

#[test]
#[ignore = "run with two throwaway Chromium profiles via tests/chromium-smoke.mjs"]
fn ambiguous_chromium_profiles_are_not_queried() {
    assert_eq!(
        std::env::var("SPOTLIGHT_CFT_FIXTURE").as_deref(),
        Ok("synthetic")
    );
    let result = history_bridge::search(
        "google-chrome-for-testing.desktop",
        "demo.test",
        0,
        8,
        || false,
    );
    assert!(matches!(result, BridgeResult::MultipleProfiles));
}

#[test]
#[ignore = "run after disconnecting the throwaway Chromium profile"]
fn disconnected_chromium_profile_does_not_provide_history() {
    assert_eq!(
        std::env::var("SPOTLIGHT_CFT_FIXTURE").as_deref(),
        Ok("synthetic")
    );
    let result = history_bridge::search(
        "google-chrome-for-testing.desktop",
        "demo.test",
        0,
        8,
        || false,
    );
    assert!(matches!(result, BridgeResult::Disconnected));
}
