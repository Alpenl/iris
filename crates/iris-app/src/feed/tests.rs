use super::*;
use iris_core::library::{Library, ProfileId};

#[test]
fn a_direct_attachment_pick_follows_the_exact_repost_and_rejects_reused_row_numbers() {
    let mut source = Feed::new(7, 41);
    let mut views = [View::new(&source), View::new(&source)];
    let session = source.version();
    let mut original = Vec::new();
    for (lane, first) in [0, 8].into_iter().enumerate() {
        let repost = source.rows()[first + 7];
        assert_eq!(source.rows()[first].post, repost.post);
        assert_eq!(source.rows()[first].attachments, repost.attachments);
        let item = Locator {
            attachment: repost.attachments[1],
            ..views[lane].row_locator(&source, repost.occurrence).unwrap()
        };
        assert_eq!(
            views[lane].select_current(&source, session, item),
            Ok(first + 7)
        );
        assert_eq!(views[lane].locator(&source), Some(item));
        views[lane].keep_draft(&source, item, "draft").unwrap();
        views[lane].save(&source);
        original.push((item, repost));
    }
    for change in [Edit::Prepend, Edit::Reverse, Edit::SwapAttachments] {
        let before = source.version();
        let late = views.each_ref().map(|v| v.locator(&source).unwrap());
        source.edit(before, change, &mut views).unwrap();
        for lane in 0..2 {
            let (item, row) = original[lane];
            let view = &mut views[lane];
            let current = view.locator(&source).unwrap();
            assert_eq!(
                (current.occurrence, current.attachment),
                (item.occurrence, item.attachment)
            );
            assert_eq!(view.row_locator(&source, row.occurrence), Some(current));
            let stale = Locator {
                attachment: row.attachments[0],
                ..late[lane]
            };
            assert_eq!(
                view.select_current(&source, before, stale),
                Err(Error::Stale)
            );
            assert_eq!(view.locator(&source), Some(current));
            assert_eq!(view.draft(&source, row), Some("draft"));
            let index = source.index(row.occurrence).unwrap();
            let first = Locator {
                attachment: row.attachments[0],
                ..current
            };
            assert_eq!(
                view.select_current(&source, source.version(), first),
                Ok(index)
            );
            assert_eq!(view.locator(&source), Some(first));
            assert_eq!(view.restore(&source), Ok(index));
            assert_eq!(view.locator(&source), Some(current));
        }
    }
    for next in [Feed::new(7, 42), Feed::new(8, 41)] {
        let mut view = View::new(&next);
        let start = view.locator(&next);
        for &(item, _) in &original {
            assert_eq!(view.select_current(&next, session, item), Err(Error::Stale));
            let mut wrong = view.row_locator(&next, item.occurrence).unwrap();
            wrong.attachment.account += 1;
            assert_eq!(
                view.select_current(&next, next.version(), wrong),
                Err(Error::Stale)
            );
            assert_eq!(view.locator(&next), start);
        }
    }
}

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

#[test]
fn attachment_return_requires_the_original_session_and_the_exact_repost() {
    let feed = Feed::new(7, 9);
    let mut pane = View::new(&feed);
    let first = pane.return_point();
    pane.select(feed.rows()[7]);
    pane.remember_top(&feed, 6, 32.);
    pane.expanded = Some(8);
    let selected = pane.locator(&feed).unwrap();
    pane.keep_draft(&feed, selected, "private").unwrap();
    let origin = pane.return_point();
    assert_eq!(origin.draft(&feed, feed.rows()[7]), None);
    assert_eq!(
        feed.resolve(Locator {
            revision: 0,
            ..selected
        }),
        Err(Error::Stale)
    );

    let mut current = View::new(&feed);
    assert_eq!(current.back(&feed, selected, &first), Err(Error::Stale));
    assert_eq!(current.selected(), first.selected());
    let mut later = Feed::new(7, 10);
    assert_eq!(later.resolve(selected), Ok(7));
    let mut reopened = View::new(&later);
    let before = reopened.locator(&later);
    assert_eq!(reopened.back(&later, selected, &origin), Err(Error::Stale));
    assert_eq!(reopened.locator(&later), before);
    assert_eq!(pane.top(&later), None);
    assert_eq!(pane.preview_index(&later, selected), None);
    assert_eq!(pane.draft(&later, later.rows()[7]), None);
    assert_eq!(
        pane.keep_draft(&later, selected, "replace"),
        Err(Error::Stale)
    );
    let version = later.version();
    assert_eq!(
        later.edit(version, Edit::Prepend, std::slice::from_mut(&mut pane)),
        Err(Error::Stale)
    );
    assert_eq!(later.version(), version);

    // Use the same profile, session, occurrences and object numbers. Only
    // the account in the underlying resource identifiers changed.
    let mut other = Feed::new(7, 9);
    for row in &mut other.rows {
        row.post.account = 41;
        for audio in &mut row.attachments {
            audio.account = 41;
        }
    }
    let mut active = View::new(&other);
    assert_eq!(active.back(&other, selected, &origin), Err(Error::Stale));
    assert_eq!(other.resolve(selected), Err(Error::DifferentContent));
    assert_eq!(pane.draft(&other, other.rows()[7]), None);
    assert_eq!(pane.top(&other), None);
    assert_eq!(pane.preview_index(&other, selected), None);
    pane.select(other.rows()[1]);
    assert_eq!(pane.locator(&feed), Some(selected));
    assert_eq!(pane.draft(&feed, feed.rows()[7]), Some("private"));
}

#[test]
fn late_preview_relocates_only_the_expanded_occurrence_and_keeps_both_panes_drafts() {
    let mut feed = Feed::new(3, 5);
    let mut panes = [View::new(&feed), View::new(&feed)];
    while feed.rows().len() < LIMIT - PAGE {
        feed.edit(feed.version(), Edit::More, &mut panes).unwrap();
    }
    let original = feed.rows()[0];
    let repost = feed.rows()[7];
    assert_eq!(original.post, repost.post);
    let first = panes[0].locator(&feed).unwrap();
    panes[0].keep_draft(&feed, first, "original").unwrap();
    for (view, text) in panes.iter_mut().zip(["left", "right"]) {
        view.select(repost);
        view.remember_top(&feed, 7, 21.5);
        view.next_attachment(&feed);
        view.expanded = Some(repost.occurrence);
        let target = view.locator(&feed).unwrap();
        view.keep_draft(&feed, target, text).unwrap();
    }
    let pending = panes[0].expanded_locator(&feed).unwrap();
    let origin = panes[0].return_point();
    panes[0].save(&feed);
    panes[1].next_attachment(&feed);
    assert_eq!(panes[1].preview_index(&feed, pending), None);
    for change in [
        Edit::Prepend,
        Edit::More,
        Edit::Reverse,
        Edit::SwapAttachments,
    ] {
        feed.edit(feed.version(), change, &mut panes).unwrap();
        assert!(!feed.current(feed.version(), pending));
        assert_eq!(
            panes[0].keep_draft(&feed, pending, "old"),
            Err(Error::Stale)
        );
        let current = feed.index(repost.occurrence).unwrap();
        assert_eq!(panes[0].preview_index(&feed, pending), Some(current));
        assert_eq!(panes[1].preview_index(&feed, pending), None);
        for (view, text) in panes.iter().zip(["left", "right"]) {
            assert_eq!(view.top(&feed), Some((current, 21.5)));
            assert_eq!(view.draft(&feed, feed.rows()[current]), Some(text));
        }
    }
    assert_eq!(feed.rows().len(), LIMIT);
    assert_eq!(panes[0].draft(&feed, original), Some("original"));
    assert_eq!(panes[1].draft(&feed, original), None);
    panes[0].select(original);
    panes[0].remember_top(&feed, 35, 17.);
    assert_eq!(panes[0].preview_index(&feed, first), None);
    let index = panes[0].back(&feed, pending, &origin).unwrap();
    assert_eq!(panes[0].top(&feed), Some((index, 21.5)));
    assert_eq!(panes[0].draft(&feed, repost), Some("left"));
    panes[0].expanded = None;
    assert_eq!(panes[0].preview_index(&feed, pending), None);
    feed.edit(feed.version(), Edit::Remove(repost.occurrence), &mut panes)
        .unwrap();
    for view in &mut panes {
        assert!(view.displaced);
        assert!(!view.drafts.contains_key(&repost.occurrence));
        assert_eq!(view.preview_index(&feed, pending), None);
        assert_eq!(view.draft(&feed, repost), None);
        assert_eq!(view.top(&feed), Some((index, 0.)));
        assert_eq!(view.back(&feed, pending, &origin), Err(Error::Missing));
    }
    assert_eq!(panes[0].restore(&feed), Err(Error::Missing));
    assert_eq!(panes[0].draft(&feed, original), Some("original"));
}

#[test]
fn a_rejected_draft_never_replaces_the_existing_text() {
    let feed = Feed::new(1, 1);
    let mut view = View::new(&feed);
    let row = feed.rows()[0];
    let key = view.locator(&feed).unwrap();
    let valid = "🦋".repeat(DRAFT_BYTES / 4);
    view.keep_draft(&feed, key, &valid).unwrap();
    for text in [
        "\n",
        "\t",
        "\u{2028}",
        "\u{2029}",
        "\u{202e}",
        &format!("{valid}a"),
    ] {
        assert_eq!(view.keep_draft(&feed, key, text), Err(Error::Limit));
        assert_eq!(view.draft(&feed, row), Some(valid.as_str()));
    }
    view.select(feed.rows()[7]);
    assert_eq!(view.keep_draft(&feed, key, ""), Err(Error::Stale));
    assert_eq!(view.draft(&feed, row), Some(valid.as_str()));
    view.select(row);
    view.keep_draft(&feed, key, "").unwrap();
    assert_eq!(view.draft(&feed, row), None);
}
