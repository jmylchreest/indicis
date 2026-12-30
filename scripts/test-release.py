"""Exercise automatic release gates without publishing or using credentials."""
import unittest
from unittest.mock import patch, call
import release as r


class Gates(unittest.TestCase):
    def test_signal(self):
        old = "# Changelog\n\n## [1.2.2] - 2025-01-01\n\nprior"
        new = "## [1.2.3] - 2025-02-01\n\n### Added\n\ntext\n\n" + old
        notes = r.release_notes("v1.2.3", new)
        self.assertTrue(notes.startswith("### Added"))
        self.assertNotIn("prior", notes)
        self.assertTrue(r.signal("v1.2.3", notes, old, ""))
        self.assertFalse(r.signal("v1.2.3", notes, new, ""))
        self.assertFalse(r.signal("v1.2.4", "", old, ""))
        with self.assertRaises(SystemExit):
            r.signal("v1.2.3", notes, old, "v1.2.2")

    @patch("release.run")
    def test_atomic_tags(self, run):
        run.return_value = ""
        self.assertIsNone(r.tag_commit("origin", ["a", "b"]))
        run.return_value = "tag refs/tags/a\nsha refs/tags/a^{}"
        with self.assertRaises(SystemExit):
            r.tag_commit("origin", ["a", "b"])
        run.return_value += "\nwrong refs/tags/b"
        with self.assertRaises(SystemExit):
            r.tag_commit("origin", ["a", "b"])
        run.return_value += "\nsha refs/tags/b^{}"
        self.assertEqual(r.tag_commit("origin", ["a", "b"]), "sha")

    @patch("release.api", return_value={"object": {"sha": "different"}})
    def test_main_moved(self, api):
        with self.assertRaises(SystemExit):
            r.head("expected")

    @patch("release.time.sleep")
    @patch("release.run")
    @patch("release.api")
    def test_retry_only_unassigned_runner(self, api, run, sleep):
        failed = dict(head_sha="abc", status="completed", conclusion="failure", run_attempt=1)
        with self.assertRaises(SystemExit):
            api.side_effect = [failed]
            r.wait(42, "different")
        for reason in ("failure", "cancelled"):
            with self.assertRaises(SystemExit):
                api.side_effect = [failed, {"jobs": [dict(id=3, conclusion=reason)]}, []]
                r.wait(42, "abc")
        run.assert_not_called()
        api.side_effect = [failed, {"jobs": [dict(id=3, conclusion="cancelled")]},
                           [{"message": "not acquired by Runner"}], dict(failed, conclusion="success")]
        r.wait(42, "abc")
        run.assert_called_once_with("gh", "run", "rerun", "42", "--job", "3")

    @patch("release.head")
    @patch("release.run")
    @patch("release.qualify", return_value=12)
    @patch("release.tag_commit", return_value="unrelated")
    def test_tag_conflict_stops_before_push(self, tag, qualify, run, head):
        with self.assertRaises(SystemExit):
            r.finish("v1.2.3", "abc", "notes")
        self.assertEqual(run.call_args_list, [call("git", "checkout", "--detach", "abc")])

    @patch("release.wait")
    @patch("release.dispatch", side_effect=[7, 8, 9])
    def test_dispatches_bound_to_the_expected_sha(self, dispatch, wait):
        self.assertEqual(r.qualify("tested", "main"), 7)
        self.assertEqual(wait.call_args_list, [call(i, "tested") for i in (7, 8, 9)])


if __name__ == "__main__":
    unittest.main()
