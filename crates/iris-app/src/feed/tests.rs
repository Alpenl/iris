use super::*;
use iris_core::library::{Library, ProfileId};

#[test]
fn top_insert_reorder_and_asset_swap_keep_both_views_and_the_exact_repost() {
    let mut feed = Feed::new(1, 9);
    let mut v = [View::new(&feed), View::new(&feed)];
    let a = feed.rows()[0];
    let b = feed.rows()[7];
    assert_eq!(a.post, b.post);
    assert_ne!(a.occurrence, b.occurrence);
    v[0].remember_top(&feed, 0, 3.5);
    v[1].remember_top(&feed, 7, 20.);
    v[1].select(b);
    v[1].expanded = Some(b.occurrence);
    v[1].next_attachment(&feed);
    v[1].save(&feed);
    let saved = v[1].locator(&feed).unwrap();
    let start = feed.version();
    for edit in [
        Edit::Prepend,
        Edit::Reverse,
        Edit::SwapAttachments,
        Edit::More,
    ] {
        feed.edit(feed.version(), edit, &mut v).unwrap();
        assert_eq!(
            v[0].top(&feed),
            Some((feed.index(a.occurrence).unwrap(), 3.5))
        );
        assert_eq!(
            v[1].top(&feed),
            Some((feed.index(b.occurrence).unwrap(), 20.))
        );
        assert_eq!(v[0].expanded, None);
        assert_eq!(v[1].expanded, Some(b.occurrence));
        assert_eq!(v[1].locator(&feed).unwrap().attachment, saved.attachment);
    }
    assert_eq!(feed.edit(start, Edit::Prepend, &mut v), Err(Error::Stale));
    assert!(!feed.current(start, saved));
    v[1].select(a);
    assert_eq!(
        v[1].restore(&feed).unwrap(),
        feed.index(b.occurrence).unwrap()
    );
    assert_eq!(v[0].selected(), a.occurrence);
    assert_eq!(v[1].selected(), b.occurrence);
}

#[test]
fn removal_reports_a_nearby_row_without_rewriting_a_saved_occurrence() {
    let mut f = Feed::new(10, 1);
    let mut v = [View::new(&f), View::new(&f)];
    v[0].select(f.rows()[7]);
    v[0].remember_top(&f, 7, 38.);
    v[0].save(&f);
    let old = v[0].locator(&f).unwrap();
    f.edit(f.version(), Edit::Remove(old.occurrence), &mut v)
        .unwrap();
    assert!(v[0].displaced);
    assert!(!v[1].displaced);
    assert_eq!(v[0].top(&f), Some((7, 0.)));
    assert_eq!(v[0].restore(&f), Err(Error::Missing));
    assert_eq!(f.resolve(old), Err(Error::Missing));
    assert_eq!(v[0].selected(), 9);
    assert_eq!(v[1].selected(), 1);
}

#[test]
fn favorite_follows_content_only_and_attachment_has_its_own_identity() {
    let mut f = Feed::new(10, 1);
    let mut library = Library::restore(ProfileId(10), []).unwrap();
    let first = f.rows()[0];
    let key = library.observe_remote(first.post, first.caption()).unwrap();
    library.mark(key, Mark::Favorite(true)).unwrap();
    let repost = f.rows()[7];
    let again = library
        .observe_remote(repost.post, repost.caption())
        .unwrap();
    assert_eq!(again, key);
    let audio = library
        .observe_remote(first.attachments[0], "音频".into())
        .unwrap();
    assert!(!library.get(audio).unwrap().favorite);
    let mut v = [View::new(&f)];
    f.edit(f.version(), Edit::Remove(first.occurrence), &mut v)
        .unwrap();
    assert!(library.get(key).unwrap().favorite);
    assert_eq!(
        Feed::object(&library.get(key).unwrap().location),
        Some(first.post.object)
    );
}

#[test]
fn session_change_rejects_stale_actions_and_wrong_content_cannot_be_relocated() {
    let f = Feed::new(1, 1);
    let later = Feed::new(1, 2);
    let other = Feed::new(2, 3);
    let original = View::new(&f).locator(&f).unwrap();
    assert_eq!(other.resolve(original), Err(Error::DifferentContent));
    assert_eq!(later.resolve(original), Ok(0));
    assert!(!later.current(f.version(), original));
    assert_eq!(
        f.resolve(Locator {
            version: 2,
            ..original
        }),
        Err(Error::Stale)
    );
    let mut changed = original;
    changed.attachment.account = 45;
    assert_eq!(f.resolve(changed), Err(Error::DifferentContent));
}

#[test]
fn paging_and_mutations_stop_at_the_budget_without_consuming_another_revision() {
    let mut f = Feed::new(1, 1);
    while f.rows().len() < LIMIT {
        f.edit(f.version(), Edit::More, &mut []).unwrap();
    }
    let last = f.version();
    assert_eq!(f.edit(last, Edit::More, &mut []), Err(Error::Limit));
    assert_eq!(f.edit(last, Edit::Prepend, &mut []), Err(Error::Limit));
    assert_eq!(f.rows().len(), LIMIT);
    assert_eq!(f.version(), last);
}
