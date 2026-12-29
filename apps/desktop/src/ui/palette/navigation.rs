//! Indices here are ephemeral focus positions. Command dispatch always checks
//! the live row handle, the typed target and the captured media generation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Position {
    Search,
    Row(usize),
    Close,
}

pub(crate) fn navigate(at: Position, count: usize, key: &str, shift: bool) -> Option<Position> {
    use Position::*;
    Some(match key {
        "up" | "down" if count > 0 => match (key, at) {
            ("up", Row(i)) if i > 0 => Row(i - 1),
            ("up", _) => Row(count - 1),
            (_, Row(i)) if i + 1 < count => Row(i + 1),
            _ => Row(0),
        },
        "tab" | "f6" => match (shift, at) {
            (false, Search) if count > 0 => Row(0),
            (true, Close) if count > 0 => Row(if key == "f6" { 0 } else { count - 1 }),
            (false, Row(i)) if key == "tab" && i + 1 < count => Row(i + 1),
            (true, Row(i)) if key == "tab" && i > 0 => Row(i - 1),
            (_, Search) | (false, Row(_)) => Close,
            (_, Close) | (true, Row(_)) => Search,
        },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use Position::*;

    #[test]
    fn tab_traverses_only_mounted_controls_in_both_directions() {
        let ring = [Search, Row(0), Row(1), Close];
        for i in 0..ring.len() {
            assert_eq!(navigate(ring[i], 2, "tab", false), Some(ring[(i + 1) % 4]));
            assert_eq!(navigate(ring[i], 2, "tab", true), Some(ring[(i + 3) % 4]));
        }
        for key in ["tab", "f6"] {
            assert_eq!(navigate(Search, 0, key, true), Some(Close));
            assert_eq!(navigate(Close, 0, key, false), Some(Search));
        }
        assert_eq!(navigate(Search, 0, "down", false), None);
    }

    #[test]
    fn arrows_wrap_the_results_and_f6_leaves_the_group() {
        assert_eq!(navigate(Search, 4, "up", false), Some(Row(3)));
        assert_eq!(navigate(Row(3), 4, "down", false), Some(Row(0)));
        assert_eq!(navigate(Row(2), 4, "f6", false), Some(Close));
        assert_eq!(navigate(Row(2), 4, "f6", true), Some(Search));
        assert_eq!(navigate(Search, 4, "f6", false), Some(Row(0)));
        assert_eq!(navigate(Close, 4, "f6", true), Some(Row(0)));
        for key in ["space", "enter", "o", "a", "right", "left"] {
            assert_eq!(navigate(Search, 4, key, false), None);
        }
    }
}
