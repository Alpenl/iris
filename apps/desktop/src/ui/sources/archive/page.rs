//! A page contains only indices into one verified central directory.
//! A folder uses its first member as the focus anchor. Its name never
//! becomes a filesystem path or a target for a network request.
use super::{PAGE, worker::Row};
use std::collections::BTreeSet;

pub(super) struct Page {
    pub prefix: String,
    pub offset: usize,
    items: Vec<usize>,
}

impl Page {
    pub fn new(rows: &[Row], prefix: &str) -> Self {
        let mut folders = BTreeSet::new();
        let mut items = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let Some(name) = row.name.strip_prefix(prefix) else {
                continue;
            };
            if let Some((folder, _)) = name.split_once('/')
                && !folders.insert(folder)
            {
                continue;
            }
            items.push(index);
        }
        Self {
            prefix: prefix.to_owned(),
            offset: 0,
            items,
        }
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn visible(&self) -> &[usize] {
        &self.items[self.offset..(self.offset + PAGE).min(self.len())]
    }

    pub fn folder<'a>(&self, path: &'a str) -> Option<&'a str> {
        let child = path.strip_prefix(&self.prefix)?.find('/')?;
        Some(&path[..self.prefix.len() + child + 1])
    }

    pub fn anchor(&self) -> Option<usize> {
        self.items.first().copied()
    }

    pub fn parent(&self, rows: &[Row]) -> Option<Self> {
        let path = self.prefix.strip_suffix('/')?;
        let prefix = &path[..path.rfind('/').map_or(0, |index| index + 1)];
        let anchor = self.anchor()?;
        let mut page = Self::new(rows, prefix);
        let index = page.items.iter().position(|&i| i == anchor)?;
        page.offset = index / PAGE * PAGE;
        Some(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str) -> Row {
        Row {
            name: name.into(),
            size: 1,
            packed: 1,
        }
    }

    #[test]
    fn folders_are_grouped_without_sorting_or_changing_approved_indices() {
        let mut rows = (0..PAGE)
            .map(|i| row(&format!("file{i}")))
            .collect::<Vec<_>>();
        for name in ["书/章/page1", "书2/page1", "书/note", "书/章/page2", "last"] {
            rows.push(row(name));
        }
        let mut root = Page::new(&rows, "");
        assert_eq!(root.visible(), (0..PAGE).collect::<Vec<_>>());
        assert_eq!(root.len(), PAGE + 3);
        root.offset = PAGE;
        assert_eq!(root.visible(), &[PAGE, PAGE + 1, PAGE + 4]);
        let name = &rows[PAGE].name;
        let book = Page::new(&rows, root.folder(name).unwrap());
        assert_eq!(book.visible(), &[PAGE, PAGE + 2]);
        let chapter = Page::new(&rows, book.folder(name).unwrap());
        assert_eq!(chapter.visible(), &[PAGE, PAGE + 3]);
        assert!(chapter.folder(name).is_none());
        let book = chapter.parent(&rows).unwrap();
        assert_eq!(book.prefix, "书/");
        let parent = book.parent(&rows).unwrap();
        assert_eq!(parent.visible(), root.visible());
        assert!(parent.visible().contains(&book.anchor().unwrap()));
        assert!(parent.parent(&rows).is_none());
    }

    #[test]
    fn last_short_page_at_the_directory_limit_contains_only_real_members() {
        let rows = (0..4096)
            .map(|i| row(&format!("pages/{i}")))
            .collect::<Vec<_>>();
        assert_eq!(Page::new(&rows, "").visible(), &[0]);
        let mut page = Page::new(&rows, "pages/");
        let mut seen = Vec::new();
        while page.offset < page.len() {
            assert!(page.visible().len() <= PAGE);
            seen.extend_from_slice(page.visible());
            page.offset += PAGE;
        }
        assert_eq!(seen, (0..4096).collect::<Vec<_>>());
        assert!(Page::new(&[], "").visible().is_empty());
    }
}
