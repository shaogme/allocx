"""Fast tests; no native code, AVX2 or timing required."""
import tempfile
import unittest
from pathlib import Path

from build import variant
from policy import MAX, TYPES, choose, expected_cost, geometry
from score import DRAWS, profile, read, signal, stats


class BudgetTests(unittest.TestCase):
    def test_known_limits(self):
        for f, target in {"s": (21, 42), "m": (10, 21), "b": (None, 2), "a": (None, 2)}.items():
            self.assertEqual(tuple(choose(TYPES[f], b) for b in (512, 1024)), target)
            for b, t in zip((512, 1024), target):
                if t is not None:
                    self.assertLessEqual(max(geometry(t, *TYPES[f])[:2]), b)
                    self.assertGreater(max(geometry(t + 1, *TYPES[f])[:2]), b)

    def test_soft_budget(self):
        self.assertEqual(choose(TYPES["s"], 512, {12, 16, 32}), 16)
        self.assertEqual(choose(TYPES["s"], 512, set()), 8)
        self.assertEqual(choose(TYPES["b"], 1024, {2}), 8)
        self.assertGreater(max(geometry(8, *TYPES["b"])[:2]), 1024)

    def test_header_padding_and_maximum_slot(self):
        leaf, _, child = geometry(8, (128, 128), (1, 1))
        self.assertGreater(leaf, child)
        self.assertEqual(geometry(128, (0, 128), (0, 128)), (128, 2176, 128))
        for t in (1, 129):
            with self.assertRaises(ValueError):
                geometry(t, *TYPES["m"])

    def test_overflow_is_not_no_fit(self):
        with self.assertRaises(OverflowError):
            choose(((MAX // 2, 1), (0, 1)), 512)
        self.assertEqual(choose(((2**61, 1), (0, 1)), MAX), 2)

    def test_cap_is_applied_before_rounding(self):
        self.assertEqual(expected_cost(21, 168, 504, 167, 64), (0, 0))
        self.assertEqual(expected_cost(21, 168, 504, 503, 64), (41, 192))
        self.assertEqual(expected_cost(21, 168, 504, 504, 64), (4096, 42560))


class GateTests(unittest.TestCase):
    def test_bootstrap_preserves_strata(self):
        self.assertEqual(len(DRAWS), 2000)
        self.assertTrue(all(i % 3 == j % 3 for row in DRAWS for i, j in enumerate(row)))
        self.assertEqual(stats([0.75] * 12)["hi"], 0.75)

    def test_noise_precedes_speed(self):
        good = dict(ratio=.85, lo=.80, hi=.89, wins=11, control_p90=.15)
        self.assertEqual(signal("32", "hit", good), "gain")
        self.assertEqual(signal("32", "hit", dict(good, control_p90=.16)), "noisy")
        self.assertEqual(signal("32", "hit", dict(good, wins=8)), "protected")
        self.assertEqual(signal("32", "replace", good), "protected")
        self.assertEqual(signal("32", "replace", dict(good, hi=1.051)), "open")
        self.assertEqual(signal("32", "replace", dict(good, lo=1.06, hi=1.1)), "loss")

    def test_bad_input_does_not_score(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "screen-profile.csv"
            path.write_text("x,y\n1\n")
            with self.assertRaises(ValueError):
                list(read(path, ["x", "y"]))
            with self.assertRaises(ValueError):
                profile(Path(d), "screen", {"s": (8, 32)})

    def test_ambiguous_template_does_not_build(self):
        with tempfile.TemporaryDirectory() as d:
            source = Path(d) / "src"
            source.mkdir()
            for occurrences in (0, 2):
                (source / "node.rs").write_text("const MIN_DEGREE: usize = 8;\n" * occurrences)
                with self.assertRaises(ValueError):
                    variant(source, Path(d) / "dest", 21)


if __name__ == "__main__":
    unittest.main()
