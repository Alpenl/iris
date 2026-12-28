"""Independent settings must still work together after a real process restart."""
import itertools
from pathlib import Path
import runpy
import unittest


UI = runpy.run_path(str(Path(__file__).with_name("test-window-interactions.py")))


def observations():
    return [
        dict(show=show, resume=resume, privacy=private, visible=show,
             opening_s=24.5 if resume else 0., reopened_s=64.5 if resume and not private else 24.,
             unchanged=private or not resume)
        for show, resume, private in itertools.product((False, True), repeat=3)
    ]


class PreferenceOutcomes(unittest.TestCase):
    def test_distinguishes_reading_from_writing(self):
        result = UI["verify_preference_outcomes"](observations())
        self.assertEqual(len(result["cases"]), 8)
        self.assertEqual(result["unobserved_read_write"], [[False, True]])
        self.assertTrue(any(c["read_previous"] and not c["saved_new"] for c in result["cases"]))

    def test_checks_individual_choices_even_when_every_pair_occurs(self):
        for column, value in (("visible", True), ("opening_s", 0.), ("reopened_s", 24.),
                              ("unchanged", True), ("reopened_s", float("nan"))):
            with self.subTest(column=column, value=value):
                rows = observations()
                rows[2][column] = value  # hidden controls, resume enabled, ordinary session
                with self.assertRaises(AssertionError):
                    UI["verify_preference_outcomes"](rows)

    def test_no_evidence_is_not_a_negative_observation(self):
        for column in ("show", "resume", "privacy", "visible", "opening_s", "reopened_s", "unchanged"):
            with self.subTest(column=column):
                rows = observations()
                rows[0][column] = None
                with self.assertRaises(AssertionError):
                    UI["verify_preference_outcomes"](rows)
        with self.assertRaises(AssertionError):
            UI["unobserved_pairs"]([{"left": False, "right": None}], "left", "right")
        for invalid in ({"a": True}, {"a": 1, "b": False}):
            with self.assertRaises(AssertionError):
                UI["unobserved_pairs"]([{"a": True, "b": False}, invalid], "a", "b")

    def test_empty_duplicate_and_partial_runs_are_not_evidence(self):
        rows = observations()
        for selected in ([], rows[:-1], rows[1:] + [rows[1]], rows + [rows[0]]):
            with self.assertRaises(AssertionError):
                UI["verify_preference_outcomes"](selected)

    def test_reading_is_not_permission_to_write(self):
        for column, value in (("unchanged", False), ("reopened_s", 64.), ("reopened_s", 0.)):
            with self.subTest(column=column):
                rows = observations()
                rows[3][column] = value
                with self.assertRaises(AssertionError):
                    UI["verify_preference_outcomes"](rows)

    def test_unobserved_pairs_are_not_automatically_requirements(self):
        rows = [{"a": True, "b": True}, {"a": False, "b": False}]
        self.assertEqual(UI["unobserved_pairs"](rows, "a", "b"), [[False, True], [True, False]])
        with self.assertRaises(AssertionError):
            UI["unobserved_pairs"]([], "a", "b")


if __name__ == "__main__":
    unittest.main()
