//! Validate offsets against the guest's current memory after every call.
//! Neither pointers nor host slices survive a call back into Wasm.
use std::ops::Range;

pub(crate) fn region(pointer: u32, length: u32, size: usize) -> Option<Range<usize>> {
    let start = pointer as usize;
    let end = start.checked_add(length as usize)?;
    (pointer != 0 && length != 0 && end <= size).then_some(start..end)
}

pub(crate) fn disjoint(input: &Range<usize>, output: &Range<usize>) -> bool {
    output.end <= input.start || input.end <= output.start
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_end_is_valid_but_null_empty_and_wraparound_are_not() {
        assert_eq!(region(1024, 20, 1044), Some(1024..1044));
        assert_eq!(region(0, 2, 8), None);
        assert_eq!(region(1, 0, 8), None);
        assert_eq!(region(1024, 21, 1044), None);
        assert_eq!(region(u32::MAX, 1, u32::MAX as usize), None);
    }

    #[test]
    fn output_cannot_alias_any_input_byte() {
        let input = 1024..2100;
        assert!(disjoint(&input, &(900..1024)));
        assert!(disjoint(&input, &(2100..2500)));
        for invalid in [900..1025, 2099..2500, 1024..2100, 1300..1400, 512..2600] {
            assert!(!disjoint(&input, &invalid));
        }
    }
}
