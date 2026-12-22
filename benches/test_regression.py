"""Contract checks for Divan and Go benchmark logs."""

import unittest

from regression import parse, report


LOG = """
   ╰─ 1000000        │          │          │
      ├─ Prefix("git ")  1 ms │ 4 ms │ 2.5 ms │ 3 ms │ 21 │ 21
╰─ publication       │          │          │
   ├─ false    8 µs │ 10 µs │ 9.1 µs │ 9 µs │ 10 │ 10
BenchmarkCandidates/1000000/prefix  200  365.4 ns/op  125 B/op  8 allocs/op
BenchmarkPublicationPurego/fuzzy=false-4  10  450 ns/op  100 docs/op  23 allocs/op
"""


class Comparison(unittest.TestCase):
    def test_units_and_labels(self):
        values = parse(LOG)
        self.assertEqual(values['Rust/1000000/Prefix("git ")'], 2500000)
        self.assertEqual(values["Rust/publication/false"], 9100)
        self.assertEqual(values["Go/Candidates/1000000/prefix"], 365.4)
        self.assertEqual(values["Go/PublicationPurego/fuzzy=false/allocs"], 23)

    def test_truncated(self):
        with self.assertRaises(ValueError):
            parse(LOG.split("Benchmark")[0])

    def test_changes(self):
        table = report({"a": 100, "b": 0, "c": 100}, {"a": 110, "b": 1, "d": 20})
        self.assertIn("+10.0% ⚠", table)
        self.assertEqual(table.count("⚠"), 2)
        self.assertIn("100.0 | — | —", table)
        self.assertIn("— | 20.0 | —", table)


if __name__ == "__main__":
    unittest.main()
