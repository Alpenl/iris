"""Check contact-sheet evidence without a desktop or any screenshot files."""
from copy import deepcopy
import unittest

if __package__:
    from ._script_loader import load_script
else:
    from _script_loader import load_script

gallery = load_script("test-photo-gallery.py")


def grid(start=0):
    return dict(first=start, end=start + 8, count=2048, columns=2, offset=-50 * start,
                row_height=100, bounds=[10, 15, 300, 320])


def evidence():
    def shot(name, start):
        return dict(name=name, elapsed_ms=20, attempts=2,
                    frames=[[gallery["colors"](i) for i in range(start, start + 6)] for _ in range(2)])

    views = [grid(2 * i) for i in range(14)]
    return dict(views=views, wheel=grid(48), first_ms=10, first_pixels_ms=30,
                sheets=[shot("first", 0), shot("wheel", 48), shot("return", 8), shot("end", 10),
                        shot("page", 14), shot("resize", 18), shot("home", 26)])


def full_observations():
    count = gallery["COUNT"]

    def view(first, *, cursor, jobs, columns=2, total=count, bounds=(10, 15, 300, 320), row_height=100, offset=None):
        if offset is None:
            offset = -(first // columns) * row_height
        end = min(total, first + columns * 4) if total else 0
        return dict(
            open=True,
            filmstrip=False,
            needed=0,
            inflight=0,
            first=first,
            end=end,
            loaded=end - first,
            count=total,
            cursor=cursor,
            columns=columns,
            offset=offset,
            row_height=row_height,
            bounds=list(bounds),
            jobs=jobs,
        )

    def shot(name, grid_view):
        cards = [index for index, _ in gallery["cells"](grid_view)]
        return dict(
            name=name,
            elapsed_ms=20.5,
            attempts=2,
            frames=[[gallery["colors"](i) for i in cards] for _ in range(2)],
        )

    first = view(0, cursor=0, jobs=8)
    selected = view(0, cursor=1, jobs=8)
    right = view(0, cursor=2, jobs=8)
    wheel = view(48, cursor=2, jobs=24)
    picked = view(48, cursor=50, jobs=24)
    returned = view(48, cursor=50, jobs=24)
    end = view(count - 8, cursor=count - 1, jobs=40)
    page = view(count - 16, cursor=count - 14, jobs=48)
    back = view(count - 16, cursor=count - 14, jobs=48)
    double = view(count - 16, cursor=count - 14, jobs=48)
    resized_first = ((count - 16) // 3) * 3
    resized = view(resized_first, cursor=count - 14, jobs=52, columns=3)
    five_star = view(0, cursor=0, jobs=53, total=1)
    four_star = view(0, cursor=0, jobs=53, total=0)
    cleared = view(0, cursor=0, jobs=60)
    home = view(0, cursor=0, jobs=60)
    views = [first, selected, right, picked, returned, end, page, back, double, resized,
             five_star, four_star, cleared, home]
    sheets = [
        shot("first", views[0]),
        shot("wheel", wheel),
        shot("return", views[4]),
        shot("end", views[5]),
        shot("page", views[7]),
        shot("resize", views[9]),
        shot("home", views[13]),
    ]
    frames = [
        dict(index=picked["cursor"], pixels=gallery["colors"](picked["cursor"])),
        dict(index=page["cursor"], pixels=gallery["colors"](page["cursor"])),
        dict(index=double["cursor"], pixels=gallery["colors"](double["cursor"])),
    ]
    return dict(
        views=views,
        wheel=wheel,
        sheets=sheets,
        frames=frames,
        inflight=3,
        first_ms=10.5,
        first_pixels_ms=31.0,
    )


class GalleryEvidence(unittest.TestCase):
    def test_clipped_rows_and_last_card(self):
        g = grid()
        g.update(offset=-60, count=5, end=5)
        self.assertEqual([i for i, _ in gallery["cells"](g)], [2, 3, 4])
        g["first"] = 3
        with self.assertRaises(AssertionError):
            list(gallery["cells"](g))

    def test_require_both_frames_at_every_position(self):
        verify = gallery["verify_sheets"]
        good = evidence()
        verify(good)
        for i in range(len(good["sheets"])):
            for frame in range(2):
                with self.subTest(i=i, frame=frame), self.assertRaises(AssertionError):
                    data = deepcopy(good)
                    data["sheets"][i]["frames"][frame][-1] = gallery["colors"](0)
                    verify(data)

    def test_reject_placeholder_missing_card_and_stale_page(self):
        verify = gallery["verify_sheets"]
        for case in ("placeholder", "missing", "stale", "time", "empty",
                     "bool_elapsed", "bool_first_pixels", "bool_first_ms"):
            data = evidence()
            sheets = data["sheets"]
            if case == "placeholder":
                sheets[0]["frames"][0][0] = [[14, 15, 17]] * 4
            elif case == "missing":
                sheets[1]["frames"][0].pop()
            elif case == "stale":
                sheets[1]["frames"] = sheets[0]["frames"]
            elif case == "time":
                data["first_pixels_ms"] = 11
            elif case == "bool_elapsed":
                sheets[0]["elapsed_ms"] = True
                data["first_pixels_ms"] = 100
            elif case == "bool_first_pixels":
                data["first_pixels_ms"] = True
            elif case == "bool_first_ms":
                data["first_ms"] = True
            else:
                sheets.pop()
            with self.subTest(case=case), self.assertRaises(AssertionError):
                verify(data)

    def test_verify_observations_enforces_all_gallery_invariants(self):
        verify = gallery["verify_observations"]
        good = full_observations()
        verify(good)

        mutations = [
            ("missing_view", lambda d: d["views"].pop()),
            ("wrong_filter_count", lambda d: d["views"][10].__setitem__("count", 2)),
            ("inflight_exceeded", lambda d: d.__setitem__("inflight", 4)),
            ("inflight_bool", lambda d: d.__setitem__("inflight", True)),
            ("first_ms_bool", lambda d: d.__setitem__("first_ms", True)),
            ("first_ms_zero", lambda d: d.__setitem__("first_ms", 0)),
            ("first_ms_nan", lambda d: d.__setitem__("first_ms", float("nan"))),
            ("unsettled_needed", lambda d: d["views"][0].__setitem__("needed", 1)),
            ("filmstrip_open", lambda d: d["views"][0].__setitem__("filmstrip", True)),
            ("cursor_out_of_view", lambda d: d["views"][0].__setitem__("cursor", 99)),
            ("over_decoded", lambda d: (d["views"][0].__setitem__("end", 20), d["views"][0].__setitem__("loaded", 20))),
            ("wheel_coupled_cursor", lambda d: d["wheel"].__setitem__("cursor", 50)),
            ("wheel_no_decode", lambda d: d["wheel"].__setitem__("jobs", d["views"][2]["jobs"])),
            ("click_visible_decoded", lambda d: d["views"][3].__setitem__("jobs", d["wheel"]["jobs"] + 1)),
            ("return_lost_offset", lambda d: d["views"][4].__setitem__("offset", d["wheel"]["offset"] + 5)),
            ("stationary_decoded", lambda d: d["views"][2].__setitem__("jobs", d["views"][0]["jobs"] + 1)),
            ("end_shallow_scroll", lambda d: (d["views"][5].__setitem__("first", 40),
                                              d["views"][5].__setitem__("end", 48),
                                              d["views"][5].__setitem__("cursor", 47))),
            ("page_deferred_scroll", lambda d: d["views"][6].__setitem__("offset", d["views"][6]["offset"] - 1000)),
            ("back_lost_scroll", lambda d: d["views"][7].__setitem__("offset", d["views"][6]["offset"] + 2)),
            ("resize_same_columns", lambda d: d["views"][9].__setitem__("columns", d["views"][8]["columns"])),
            ("resize_dropped_cursor", lambda d: d["views"][9].__setitem__("cursor", d["views"][8]["cursor"] + 1)),
            ("missing_opened_frame", lambda d: d["frames"].pop()),
            ("wrong_opened_index", lambda d: d["frames"][0].__setitem__("index", 0)),
            ("stale_opened_pixels", lambda d: d["frames"][1].__setitem__("pixels", gallery["colors"](0))),
        ]
        for name, mutate in mutations:
            with self.subTest(case=name):
                data = deepcopy(good)
                mutate(data)
                with self.assertRaises(AssertionError):
                    verify(data)


if __name__ == "__main__":
    unittest.main()
