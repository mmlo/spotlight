use spotlight::history;

#[test]
#[ignore = "run with a throwaway open Firefox profile via tests/firefox-smoke.py"]
fn live_firefox_history_requires_no_extension() {
    assert_eq!(
        std::env::var("SPOTLIGHT_FIREFOX_FIXTURE").as_deref(),
        Ok("synthetic")
    );
    let found =
        history::search_cancellable("firefox.desktop", "demo.test", 0, 8, || false).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(
        url::Url::parse(&found[0].url).unwrap().path(),
        "/new-firefox-visit"
    );
    assert!(found[0].last_visit_unix_seconds.is_some());
}
