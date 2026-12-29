//! A separately built guest defines the format, page labels and locators.
//! These expectations are test data only. The desktop picks an extensionless
//! file or an unrelated .future object using its ordinary viewer path.
use super::*;

const CARDS: &[u8] = "LEAF1\nrain|晴天|fog".as_bytes();

impl Exercise<'_> {
    fn leaf_ready(&mut self, list: &Candidates, locator: Option<String>) -> (Lease, Ready) {
        if list.selection.local().is_some() {
            let (lease, pending) = list.start(self.center, self.key, locator).unwrap();
            return (lease, block_on(pending.recv()).unwrap());
        }
        let wire = chunked(CARDS, CARDS.len(), "v1");
        let (lease, receipt) = self.request(list, locator, "0-20", &wire, || {});
        (lease, receipt.unwrap())
    }

    fn leaf_pages(&mut self, list: &Candidates) {
        // Inject a stale target below the UI action layer. The SDK example's
        // second page cannot open a Leaf card or silently fall back to page 1.
        let (lease, ready) = self.leaf_ready(list, Some("line-2".into()));
        assert!(self.finish(list, &lease, ready).is_err());
        self.release(&lease);
        assert!(list.current(self.center, self.key).is_some());

        let mut locator = Action::Open.locator(None).unwrap();
        for (number, body, action, target) in [
            (1, "rain", Action::NextPage, "leaf-2"),
            (2, "晴天", Action::NextPage, "leaf-3"),
            (3, "fog", Action::PreviousPage, "leaf-2"),
            (2, "晴天", Action::PreviousPage, "leaf-1"),
            (1, "rain", Action::NextPage, "leaf-2"),
        ] {
            let (lease, ready) = self.leaf_ready(list, locator);
            let page = self.finish(list, &lease, ready).unwrap();
            let (_, selected, _) = list.current(self.center, self.key).unwrap();
            let text = presentation::page_text(selected.id(), selected.version(), &page).unwrap();
            assert_eq!(
                text,
                format!("studio.leaf 0.0.1 · 位置 leaf-{number}\nLeaf {number}/3\n\n{body}")
            );
            if number == 1 {
                assert!(Action::PreviousPage.locator(Some(&page)).is_err());
            } else if number == 3 {
                assert!(Action::NextPage.locator(Some(&page)).is_err());
            }
            locator = action.locator(Some(&page)).unwrap();
            assert_eq!(locator.as_deref(), Some(target));
            self.release(&lease);
            assert_eq!(self.center.inspect(|_, sessions| sessions.len()), Some(0));
        }
        self.server.quiet();
    }

    fn leaf_refusals(&mut self) {
        // Wrong guest, empty middle card and a truncated large selection.
        // A matching prefix alone must never authorize a display or tail GET.
        let mut block = vec![b'x'; CHUNK_LIMIT];
        block[..6].copy_from_slice(b"LEAF1\n");
        let malformed = b"LEAF1\nrain||fog";
        for (body, total, matches) in [
            (CONTENT, CONTENT.len(), false),
            (&malformed[..], malformed.len(), true),
            (block.as_slice(), CHUNK_LIMIT + 1, true),
        ] {
            let mut source = self.server.browse(self.key.0, total as u64);
            let list = self.review(&mut source, 53);
            let spec = list.offers[0].viewer().unwrap();
            assert_eq!(
                spec.matches(list.selection.extension.as_deref(), body),
                matches
            );
            let wire = chunked(body, total, "v1");
            let range = format!("0-{}", body.len() - 1);
            let (lease, receipt) = self.request(&list, None, &range, &wire, || {});
            assert!(self.finish(&list, &lease, receipt.unwrap()).is_err());
            self.release(&lease);
            assert!(list.current(self.center, self.key).is_some());
            source.assert_listed();
            self.server.quiet();
        }
    }
}

pub(in crate::ui::plugins) fn exercise(center: &mut PluginCenter, key: Profile, root: &Path) {
    let path = root.join("untitled-leaf");
    fs::write(&path, CARDS).unwrap();
    let view = center.reserve_viewer(key).unwrap();
    let selection = Origin::Local(path.clone())
        .prepare(key.0, view)
        .unwrap()
        .bind(
            Scope::normal(key.0, 51, view, 0),
            Instant::now() + Duration::from_secs(60),
            &CancelToken::new(),
        )
        .unwrap();
    let mut local = Candidates::collect(center, key, selection).unwrap();
    assert_eq!(local.offers.len(), 1);
    assert!(local.start(center, key, None).is_err());
    check_package(
        local.current(center, key).unwrap(),
        local.selection.local(),
        local.selection.input.token(),
    )
    .unwrap();
    local.checked = true;
    {
        let mut reader = local.selection.reader().unwrap();
        assert_eq!(reader.read_at(11, 6).unwrap(), "晴天".as_bytes());
        assert_eq!(reader.read_at(20, 2), Err(ReadError::InvalidRange));
        reader.cancel.cancel();
        assert_eq!(reader.read_at(0, 1), Err(ReadError::Revoked));
    }
    let mut test = Exercise {
        center,
        key,
        server: Server::loopback(),
    };
    test.leaf_pages(&local);
    test.leaf_refusals();
    let mut directory = test.server.browse(key.0, CARDS.len() as u64);
    let remote = test.review(&mut directory, 52);
    test.leaf_pages(&remote);
    directory.assert_listed();

    // Pending receipts may not resurrect an expired browser selection or
    // a revoked installation. Closing the browser leaves local work intact.
    let (one, first) = test.leaf_ready(&local, None);
    let (two, second) = test.leaf_ready(&remote, None);
    assert_eq!(test.center.inspect(|_, sessions| sessions.len()), Some(2));
    drop(directory);
    assert!(test.finish(&remote, &two, second).is_err());
    assert!(remote.start(test.center, key, None).is_err());
    test.release(&two);
    assert!(local.current(test.center, key).is_some());
    let active = test
        .center
        .snapshot(ProfileMode::Normal, Filters::default(), None);
    assert!(test.center.revoke_fixture(key, &active));
    assert!(test.finish(&local, &one, first).is_err());
    assert!(local.start(test.center, key, None).is_err());
    test.drain();
    assert_eq!(fs::read(path).unwrap(), CARDS);
}
