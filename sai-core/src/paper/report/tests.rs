use super::*;

#[test]
fn window_normalizes_offsets_and_includes_the_full_utc_day() {
    let window =
        Window::parse(Some("2026-12-10T01:00:00+01:00"), Some("2026-12-10"))
            .unwrap();
    assert_eq!(
        window.since.unwrap(),
        timestamp("2026-12-10T00:00:00Z").unwrap()
    );
    assert_eq!(
        window.until.unwrap(),
        timestamp("2026-12-10T23:59:59.999999999Z").unwrap()
    );
    assert!(Window::parse(Some("2026-12-11"), Some("2026-12-10")).is_err());
}
