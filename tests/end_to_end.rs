//! End-to-end flows across layers (§28.2 "Integration").
//!
//! These wire the real engine to the real store and the real cookie jar, and drive them
//! the way a user would. No network: responses are the frozen fixtures, fed through the
//! same `parse_response` the network task calls.

use sem_config::{CookiePolicy, Keymap, Settings};
use sem_core::{Document, FieldState, FormIntent};
use sem_engine::{Command, Effect, Engine, HistoryEntry, LoadRequest};
use sem_net::{CookieJar, RequestContext};
use sem_store::Store;
use std::path::PathBuf;
use url::Url;

fn fixture(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("fixture {name}: {e}"))
}

fn engine() -> Engine {
    Engine::new(Settings::default(), Keymap::default_validated())
}

/// Feed a fixture into the active tab exactly as a completed load would.
fn load(engine: &mut Engine, url: &str, fixture_name: &str, content_type: &str) {
    let u = Url::parse(url).unwrap();
    let parsed = sem_engine::parse_response(
        fixture(fixture_name).as_bytes(),
        Some(&u),
        Some(content_type),
        &engine.settings,
    );
    let tab = engine.tab().id;
    engine
        .tab_mut()
        .history
        .push(HistoryEntry::new(u.clone(), "loading".into()));
    let request = LoadRequest {
        tab,
        url: u,
        cache_mode: sem_net::CacheMode::Normal,
        post: None,
        referrer: None,
        restore_anchor: None,
        fragment: None,
    };
    engine.complete_load(tab, parsed, &request);
}

// ---------------------------------------------------------------------------
// §30.6 — log in, keep the session, survive a restart
// ---------------------------------------------------------------------------

#[test]
fn login_produces_a_correct_post_and_the_session_survives_a_restart() {
    let mut engine = engine();
    load(
        &mut engine,
        "https://news.test/members-only",
        "html/login-wall.html",
        "text/html",
    );

    // The page is walled, and the login form is expanded and ready.
    assert!(engine.document().unwrap().capabilities.content_truncated);
    let form_id = engine
        .document()
        .unwrap()
        .forms
        .iter()
        .find(|f| f.intent.value == FormIntent::Login)
        .expect("a login form")
        .id;

    // Type credentials the way the UI does.
    let (email_id, password_id) = {
        let form = engine.document().unwrap().form(form_id).unwrap();
        let mut fields = form.visible_fields();
        (fields.next().unwrap().id, fields.next().unwrap().id)
    };
    engine.set_field_value(email_id, "ada@example.test");
    engine.set_field_value(password_id, "correct horse");

    // Submit, and check the exact bytes.
    let effect = engine.submit_form(form_id);
    let request = match effect {
        Effect::Load(r) => r,
        other => panic!("expected a load, got {other:?}"),
    };
    assert_eq!(request.url.as_str(), "https://news.test/session");
    let post = request.post.expect("a POST body");
    let body = String::from_utf8(post.bytes).unwrap();
    assert!(body.contains("email=ada%40example.test"));
    assert!(body.contains("password=correct+horse"));

    // The server sets a session cookie.
    let mut jar = CookieJar::new(CookiePolicy::BlockThirdParty);
    let url = Url::parse("https://news.test/session").unwrap();
    let ctx = RequestContext::new(&url, None, true);
    jar.store(
        "session=abc123; Path=/; Secure; HttpOnly; Max-Age=86400",
        &url,
        &ctx,
    )
    .expect("the cookie must be accepted");

    // The next request to the site carries it.
    let next = RequestContext::new(
        &Url::parse("https://news.test/members-only").unwrap(),
        None,
        true,
    );
    assert_eq!(jar.header_for(&next).as_deref(), Some("session=abc123"));

    // It survives a restart: persist, then reload into a fresh jar.
    let store = Store::in_memory().unwrap();
    let persisted: Vec<sem_store::PersistedCookie> =
        jar.export_persistent().iter().map(to_persisted).collect();
    assert_eq!(persisted.len(), 1, "a persistent cookie must be written");
    store.save_cookies(&persisted).unwrap();

    let restored = store.load_cookies().unwrap();
    let mut fresh = CookieJar::new(CookiePolicy::BlockThirdParty);
    fresh.import(restored.iter().filter_map(from_persisted).collect());
    let after_restart = RequestContext::new(
        &Url::parse("https://news.test/members-only").unwrap(),
        None,
        true,
    );
    assert_eq!(
        fresh.header_for(&after_restart).as_deref(),
        Some("session=abc123"),
        "the session must survive a restart"
    );
}

#[test]
fn a_session_only_policy_writes_nothing_to_disk() {
    // §14.1: "session-only" must mean it.
    let mut jar = CookieJar::new(CookiePolicy::SessionOnly);
    let url = Url::parse("https://news.test/").unwrap();
    let ctx = RequestContext::new(&url, None, true);
    jar.store("session=abc; Max-Age=86400", &url, &ctx).unwrap();
    assert!(jar.export_persistent().is_empty());
}

// ---------------------------------------------------------------------------
// §30.13 — save offline, reopen with no network
// ---------------------------------------------------------------------------

#[test]
fn a_page_saved_offline_reopens_identically_with_no_network() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db.sqlite"), &dir.path().join("offline")).unwrap();

    let mut engine = engine();
    load(
        &mut engine,
        "https://blog.test/ownership",
        "html/article.html",
        "text/html",
    );
    let original = engine.document().unwrap().clone();

    let entry = store.save_offline(&original).unwrap();
    assert!(entry.bytes > 0);
    assert_eq!(entry.schema_version, sem_core::SCHEMA_VERSION);

    // Reopen. Nothing touches the network.
    let restored = store.load_offline("https://blog.test/ownership").unwrap();
    assert_eq!(restored.title, original.title);
    assert_eq!(restored.plain_text(), original.plain_text());
    assert_eq!(restored.pattern, original.pattern);
    assert_eq!(restored.links.len(), original.links.len());
    assert_eq!(restored.forms.len(), original.forms.len());
    assert_eq!(restored.source, sem_core::SourceKind::Offline);
    assert_eq!(restored.status, sem_core::PageStatus::Offline);

    // It renders through the same pipeline.
    let rendered = render(&restored, 72);
    assert!(rendered.contains("# Understanding Ownership"));
    assert!(rendered.contains("The three rules"));

    // And it is searchable alongside history.
    assert!(!store.search_text("ownership", 10).unwrap().is_empty());
}

#[test]
fn a_saved_page_from_an_older_format_is_reported_not_misread() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(&dir.path().join("db.sqlite"), &dir.path().join("offline")).unwrap();

    let mut engine = engine();
    load(
        &mut engine,
        "https://blog.test/ownership",
        "html/article.html",
        "text/html",
    );
    store.save_offline(engine.document().unwrap()).unwrap();

    // Simulate a page written by an older build.
    let raw = Store::open(&dir.path().join("db.sqlite"), &dir.path().join("offline")).unwrap();
    drop(raw);
    let conn = rusqlite_bump(&dir.path().join("db.sqlite"));
    assert!(conn, "the schema version should have been changed");

    let store = Store::open(&dir.path().join("db.sqlite"), &dir.path().join("offline")).unwrap();
    match store.load_offline("https://blog.test/ownership") {
        Err(sem_store::StoreError::SchemaMismatch { found, expected }) => {
            assert_ne!(found, expected);
        }
        other => panic!("expected a schema mismatch, got {other:?}"),
    }
}

/// Bump a saved page's recorded schema version, to simulate an older build's output.
fn rusqlite_bump(db: &std::path::Path) -> bool {
    // Done through the public API surface the store exposes: reopening and editing the
    // row directly is what an old profile would look like on disk.
    let Ok(conn) = rusqlite_open(db) else {
        return false;
    };
    conn.execute("UPDATE offline SET schema_version = 9999", [])
        .is_ok()
}

fn rusqlite_open(db: &std::path::Path) -> Result<rusqlite::Connection, rusqlite::Error> {
    rusqlite::Connection::open(db)
}

// ---------------------------------------------------------------------------
// §30.11, §30.12 — history, back/forward, search
// ---------------------------------------------------------------------------

#[test]
fn browsing_records_history_and_makes_it_searchable() {
    let store = Store::in_memory().unwrap();
    let mut engine = engine();

    load(
        &mut engine,
        "https://blog.test/ownership",
        "html/article.html",
        "text/html",
    );
    store.record_visit(engine.document().unwrap()).unwrap();

    load(
        &mut engine,
        "https://shop.test/browse",
        "html/listing.html",
        "text/html",
    );
    store.record_visit(engine.document().unwrap()).unwrap();

    let history = store.history(10).unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].url, "https://shop.test/browse", "newest first");
    assert_eq!(history[0].pattern, "listing");

    // §30.12: full-text search across everything read.
    let hits = store.search_text("garbage collector", 10).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].url, "https://blog.test/ownership");
    assert!(hits[0].snippet.contains('['), "the match must be marked");
}

#[test]
fn back_and_forward_restore_the_reading_position() {
    // §30.11.
    let mut engine = engine();
    load(
        &mut engine,
        "https://blog.test/ownership",
        "html/article.html",
        "text/html",
    );

    // Read partway down, then leave.
    let anchor = engine
        .document()
        .unwrap()
        .outline
        .get(1)
        .map(|e| e.node_id)
        .unwrap();
    engine.tab_mut().checkpoint(Some(anchor), 45);

    load(
        &mut engine,
        "https://shop.test/browse",
        "html/listing.html",
        "text/html",
    );

    match engine.dispatch(Command::Back, 1) {
        Effect::Load(r) => {
            assert_eq!(r.url.as_str(), "https://blog.test/ownership");
            assert_eq!(
                r.restore_anchor,
                Some(anchor),
                "the position must come back"
            );
        }
        other => panic!("expected a load, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// §30.3 — search home, then results
// ---------------------------------------------------------------------------

#[test]
fn a_search_box_is_content_then_becomes_a_control() {
    let mut engine = engine();

    load(
        &mut engine,
        "https://search.test/",
        "html/search-home.html",
        "text/html",
    );
    assert!(
        engine.document().unwrap().primary_form().is_some(),
        "the box is the content"
    );
    assert!(engine.document().unwrap().policy().form_as_content);

    // Typing and submitting produces the right GET.
    let form_id = engine.document().unwrap().forms[0].id;
    let field_id = engine
        .document()
        .unwrap()
        .form(form_id)
        .unwrap()
        .visible_fields()
        .next()
        .unwrap()
        .id;
    engine.set_field_value(field_id, "rust ownership");
    match engine.submit_form(form_id) {
        Effect::Load(r) => {
            assert_eq!(
                r.url.as_str(),
                "https://search.test/results?q=rust+ownership"
            );
            assert!(r.post.is_none(), "a GET form carries no body");
        }
        other => panic!("expected a load, got {other:?}"),
    }

    // The results page demotes it again.
    load(
        &mut engine,
        "https://shop.test/browse",
        "html/listing.html",
        "text/html",
    );
    assert!(engine.document().unwrap().primary_form().is_none());
}

// ---------------------------------------------------------------------------
// Tabs and sessions
// ---------------------------------------------------------------------------

#[test]
fn tabs_survive_a_crash_and_come_back_suspended() {
    // §30.11 and §20.
    let dir = tempfile::tempdir().unwrap();
    let session_path = dir.path().join("session.json");

    let mut engine = engine();
    load(
        &mut engine,
        "https://blog.test/ownership",
        "html/article.html",
        "text/html",
    );
    engine.dispatch(Command::TabNew(None), 1);
    load(
        &mut engine,
        "https://shop.test/browse",
        "html/listing.html",
        "text/html",
    );

    // A crash is just "the process ended without a clean shutdown"; the session file is
    // written as it goes.
    engine.session().save(&session_path).unwrap();
    drop(engine);

    let restored = sem_engine::Session::load(&session_path).expect("the session must survive");
    let mut fresh = self::engine();
    fresh.restore_session(&restored);

    assert_eq!(fresh.tabs.len(), 2);
    assert_eq!(
        fresh.tabs[1].url.as_ref().unwrap().as_str(),
        "https://shop.test/browse"
    );
    // Suspended, not refetched: twenty tabs must not mean twenty requests at startup.
    assert!(fresh.tabs.iter().all(|t| t.suspended));
    assert!(fresh.tabs.iter().all(|t| t.page.is_none()));
}

// ---------------------------------------------------------------------------
// Bookmarks and downloads
// ---------------------------------------------------------------------------

#[test]
fn bookmarking_the_current_page_round_trips() {
    let store = Store::in_memory().unwrap();
    let mut engine = engine();
    load(
        &mut engine,
        "https://blog.test/ownership",
        "html/article.html",
        "text/html",
    );

    assert_eq!(
        engine.dispatch(Command::BookmarkAdd, 1),
        Effect::AddBookmark
    );

    let doc = engine.document().unwrap();
    store
        .add_bookmark(
            doc.url.as_ref().unwrap(),
            &doc.display_title(),
            &["rust".into()],
        )
        .unwrap();

    let marks = store.bookmarks().unwrap();
    assert_eq!(marks.len(), 1);
    assert_eq!(marks[0].title, "Understanding Ownership in Rust");
    assert_eq!(marks[0].tags, ["rust"]);
    assert!(store.is_bookmarked("https://blog.test/ownership").unwrap());
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn render(doc: &Document, width: usize) -> String {
    let mut cache = sem_ui::LayoutCache::new();
    let opts = sem_ui::RenderOptions {
        width,
        direction: doc.direction,
        bidi: true,
        show_all: false,
        image_width: 80,
        max_image_rows: 20,
        images: false,
        cell_px: sem_ui::render::DEFAULT_CELL_PX,
    };
    cache
        .layout(doc, &opts)
        .iter()
        .map(|r| r.line.plain_text())
        .collect::<Vec<_>>()
        .join("\n")
}

fn to_persisted(c: &sem_net::Cookie) -> sem_store::PersistedCookie {
    sem_store::PersistedCookie {
        name: c.name.clone(),
        value: c.value.clone(),
        domain: c.domain.clone(),
        path: c.path.clone(),
        expires: c.expires.and_then(|e| {
            e.duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_secs() as i64)
        }),
        secure: c.secure,
        http_only: c.http_only,
        same_site: match c.same_site {
            sem_net::SameSite::Strict => "strict".into(),
            sem_net::SameSite::Lax => "lax".into(),
            sem_net::SameSite::None => "none".into(),
        },
        host_only: c.host_only,
        created: c
            .created
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
    }
}

// ---------------------------------------------------------------------------
// The zapper and ad blocking (§8)
// ---------------------------------------------------------------------------

const SHOP: &str = "<html><head><title>Widgets</title></head><body><main>\
     <h1>Widgets</h1>\
     <p>The thing you came to read.</p>\
     <div class='signup-nag'><p>Join our mailing list!</p></div>\
     <div class='ad-banner'><p>Buy a boat today.</p></div>\
     </main></body></html>";

/// Load a page the way the network task does, with the rules a real profile would supply.
fn load_with_zaps(engine: &mut Engine, url: &str, html: &str, store: &Store) {
    let u = Url::parse(url).unwrap();
    let zaps = store
        .zaps_for_host(u.host_str().unwrap_or_default())
        .unwrap();
    let filter = sem_net::ContentFilter::builtin();
    let parsed = sem_engine::parse_response_with(
        html.as_bytes(),
        Some(&u),
        Some("text/html"),
        &engine.settings,
        sem_engine::PageFilters {
            filter: Some(&filter),
            zaps: Some(&zaps),
        },
    );
    let tab = engine.tab().id;
    engine
        .tab_mut()
        .history
        .push(HistoryEntry::new(u.clone(), "t".into()));
    engine.complete_load(
        tab,
        parsed,
        &LoadRequest {
            tab,
            url: u,
            cache_mode: sem_net::CacheMode::Normal,
            post: None,
            referrer: None,
            restore_anchor: None,
            fragment: None,
        },
    );
}

/// The whole promise, end to end: zap it, and it is still gone after a reload — until it
/// is reset, and then it is back.
#[test]
fn a_zapped_element_stays_hidden_across_loads_until_it_is_reset() {
    let store = Store::in_memory().unwrap();
    let mut e = engine();

    load_with_zaps(&mut e, "https://shop.test/item", SHOP, &store);
    assert!(e.document().unwrap().plain_text().contains("mailing list"));

    // Pick the nag and hide it. The picker starts at the first block, so walk to it.
    e.toggle_zap();
    for _ in 0..e.zap_candidates().len() {
        let here = e
            .zap
            .and_then(|p| e.document().and_then(|d| d.root.find(p.node)))
            .map(|n| n.plain_text())
            .unwrap_or_default();
        if here.contains("mailing list") {
            break;
        }
        e.zap_key(sem_engine::ZapAction::Next);
    }
    e.zap_key(sem_engine::ZapAction::Widen);
    let Effect::ZapAdd {
        domain,
        selector,
        preview,
    } = e.zap_key(sem_engine::ZapAction::Confirm)
    else {
        panic!("the picker did not produce a rule");
    };
    assert_eq!(selector, "div.signup-nag");
    store
        .add_zap(&sem_core::ZapRule::new(&domain, &selector).with_preview(&preview))
        .unwrap();

    // Load the same page again from scratch: still gone, with nothing left behind.
    let mut e = engine();
    load_with_zaps(&mut e, "https://shop.test/item", SHOP, &store);
    let text = e.document().unwrap().plain_text();
    assert!(!text.contains("mailing list"), "{text}");
    assert!(text.contains("The thing you came to read."));

    // A different site is not affected by a rule scoped to this one.
    let mut other = engine();
    load_with_zaps(&mut other, "https://elsewhere.test/x", SHOP, &store);
    assert!(other
        .document()
        .unwrap()
        .plain_text()
        .contains("mailing list"));

    // Reset, and it comes back.
    assert_eq!(store.clear_zaps(Some("shop.test")).unwrap(), 1);
    let mut e = engine();
    load_with_zaps(&mut e, "https://shop.test/item", SHOP, &store);
    assert!(e.document().unwrap().plain_text().contains("mailing list"));
}

/// The other half of the ask: ads are gone without anyone pointing at them.
#[test]
fn ads_are_hidden_by_the_built_in_rules_with_no_user_action() {
    let store = Store::in_memory().unwrap();
    let mut e = engine();
    load_with_zaps(&mut e, "https://shop.test/item", SHOP, &store);

    let doc = e.document().unwrap();
    let text = doc.plain_text();
    assert!(!text.contains("Buy a boat"), "{text}");
    assert!(text.contains("The thing you came to read."));
    // And it is recorded, not silently dropped — §8 requires every removal to be
    // explainable and recoverable.
    assert!(doc
        .filter
        .removals
        .iter()
        .any(|r| r.reason == sem_core::RemovalReason::Advertisement));
    assert!(!doc.rejected.is_empty());
}

/// Turning cosmetic filtering off must actually turn it off — a setting that does
/// nothing is worse than no setting.
#[test]
fn cosmetic_filtering_can_be_switched_off() {
    let store = Store::in_memory().unwrap();
    let mut e = engine();
    e.settings.privacy.cosmetic_filtering = false;
    e.settings.privacy.boilerplate_removal = false;
    load_with_zaps(&mut e, "https://shop.test/item", SHOP, &store);
    assert!(e.document().unwrap().plain_text().contains("Buy a boat"));
}

fn from_persisted(p: &sem_store::PersistedCookie) -> Option<sem_net::Cookie> {
    use std::time::{Duration, UNIX_EPOCH};
    Some(sem_net::Cookie {
        name: p.name.clone(),
        value: p.value.clone(),
        domain: p.domain.clone(),
        path: p.path.clone(),
        expires: p
            .expires
            .and_then(|e| u64::try_from(e).ok())
            .and_then(|s| UNIX_EPOCH.checked_add(Duration::from_secs(s))),
        secure: p.secure,
        http_only: p.http_only,
        same_site: match p.same_site.as_str() {
            "strict" => sem_net::SameSite::Strict,
            "none" => sem_net::SameSite::None,
            _ => sem_net::SameSite::Lax,
        },
        host_only: p.host_only,
        last_access: std::time::SystemTime::now(),
        created: std::time::SystemTime::now(),
    })
}

/// Unused today; keeps the import honest if a field-state assertion is added.
#[allow(dead_code)]
fn _field_state_marker(_s: &FieldState) {}
