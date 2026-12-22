//! Comment threads belong to one artifact, not to its name: an artifact made again under a name
//! whose old artifact went to the trash starts with no comments.

mod common;
use artifacts::comments::Delivery;
use artifacts::Key;
use common::World;

fn id_of(w: &World, path: &str) -> String {
    let id = w.meta(path)["id"].as_str().expect("new records an id").to_string();
    assert!(id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()), "{id}");
    id
}

#[test]
fn c1_a_remade_artifact_under_a_trashed_name_starts_an_empty_thread() {
    let w = World::new();
    w.run(&["new", "reviews", "widget", "--title", "First"]).ok();
    let first = id_of(&w, "reviews/widget");
    let store = w.store();
    let key = Key::parse("reviews/widget").unwrap();
    let (old, c1) = store.add_comment(&key, "owner", "Make the header smaller.").unwrap();
    assert!(w.state.join(format!("comments/{first}.jsonl")).is_file(), "the thread is filed by the artifact's id");
    assert_eq!(store.undelivered(), [(old.clone(), vec![c1.id.clone()])]);
    // touch and add keep the id.
    w.run(&["touch", "reviews/widget", "--title", "First, again"]).ok();
    assert_eq!(id_of(&w, "reviews/widget"), first);
    assert_eq!(store.comments(&key).unwrap().len(), 1);

    w.run(&["rm", "reviews/widget"]).ok();
    assert!(store.comments(&key).unwrap().is_empty(), "no artifact, no thread");
    assert!(store.undelivered().is_empty(), "a trashed artifact's comments wait for nobody");
    w.run(&["new", "reviews", "widget", "--title", "Second"]).ok();
    let second = id_of(&w, "reviews/widget");
    assert_ne!(first, second, "a new artifact gets a new id");
    assert!(store.comments(&key).unwrap().is_empty(), "the old thread stays with the trashed artifact");
    assert!(store.undelivered().is_empty());

    let (new, c2) = store.add_comment(&key, "owner", "A note on the new page.").unwrap();
    assert_ne!(new, old);
    assert_eq!(new.key, old.key);
    assert_eq!(store.undelivered(), [(new.clone(), vec![c2.id.clone()])]);
    // A delivery noted on the old thread lands there and nowhere else.
    let gone = Delivery { at: "t".into(), sent: false, why: Some("gone".into()), ..Delivery::default() };
    store.note_delivery(&old, std::slice::from_ref(&c1.id), &gone).unwrap();
    let kept = store.thread_comments(&old).unwrap();
    assert_eq!((kept.len(), kept[0].delivery.as_ref().and_then(|d| d.why.as_deref())), (1, Some("gone")));
    let now = store.comments(&key).unwrap();
    assert_eq!((now.len(), now[0].text.as_str(), now[0].delivery.is_none()), (1, "A note on the new page.", true));

    // The thread comes back with its artifact.
    w.run(&["rm", "reviews/widget"]).ok();
    w.run(&["restore", "reviews/widget"]).ok();
    assert_eq!(id_of(&w, "reviews/widget"), second);
    assert_eq!(store.comments(&key).unwrap()[0].id, c2.id);
}

#[test]
fn c2_an_artifact_made_before_ids_keeps_its_thread_by_name() {
    let w = World::new();
    let dir = w.root.join("plans/old");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("meta.json"), "{\n  \"title\": \"Old\",\n  \"category\": \"plans\"\n}\n").unwrap();
    let store = w.store();
    let key = Key::parse("plans/old").unwrap();
    let (t, c) = store.add_comment(&key, "owner", "Still here?").unwrap();
    assert!(w.state.join("comments/plans__old.jsonl").is_file());
    assert_eq!(store.undelivered(), [(t, vec![c.id.clone()])]);
    // An update does not give it an id: that would leave its thread behind.
    w.run(&["touch", "plans/old"]).ok();
    assert!(w.meta("plans/old").get("id").is_none());
    assert_eq!(store.comments(&key).unwrap()[0].id, c.id);
    // Made again under the same name, it starts empty; the old file stays for the trashed one.
    w.run(&["rm", "plans/old"]).ok();
    w.run(&["new", "plans", "old", "--title", "New"]).ok();
    id_of(&w, "plans/old");
    assert!(store.comments(&key).unwrap().is_empty());
    assert!(store.undelivered().is_empty());
    assert!(w.state.join("comments/plans__old.jsonl").is_file());
}
