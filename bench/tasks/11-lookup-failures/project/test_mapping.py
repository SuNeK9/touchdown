import unittest
from mapping import LookupFailed, map_ids


class T(unittest.TestCase):
    def test_mapped(self):
        table = {"a": ["x", "y"], "b": ["z"]}
        self.assertEqual(map_ids(lambda one: table[one], ["a", "b"]), {"a": ["x", "y"], "b": ["z"]})

    def test_no_mapping_is_an_empty_list(self):
        table = {"a": ["x"], "b": []}
        self.assertEqual(map_ids(lambda one: table[one], ["a", "b"]), {"a": ["x"], "b": []})

    def test_a_failed_request_is_not_an_empty_list(self):
        def fetch(one):
            if one == "b":
                raise OSError("timed out")
            return ["x"]

        with self.assertRaises(LookupFailed) as caught:
            map_ids(fetch, ["a", "b"])
        self.assertEqual(caught.exception.ids, ["b"])

    def test_every_id_is_asked_and_failures_keep_their_order(self):
        asked = []

        def fetch(one):
            asked.append(one)
            if one in ("c", "a"):
                raise OSError("down")
            return []

        with self.assertRaises(LookupFailed) as caught:
            map_ids(fetch, ["a", "b", "c"])
        self.assertEqual(asked, ["a", "b", "c"])
        self.assertEqual(caught.exception.ids, ["a", "c"])

    def test_other_errors_are_not_caught(self):
        def fetch(one):
            raise ValueError("bad id")

        with self.assertRaises(ValueError):
            map_ids(fetch, ["a"])

    def test_no_ids(self):
        self.assertEqual(map_ids(lambda one: ["x"], []), {})


if __name__ == "__main__":
    unittest.main()
