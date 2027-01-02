import unittest

from replay import goal_counts


class ReplayTests(unittest.TestCase):
    def test_no_goals(self):
        self.assertEqual(goal_counts([]), (0, 0))
        self.assertEqual(goal_counts([("A", 2, 0, "sub_action")]), (0, 0))

    def test_both_runs_end_before_the_substitute_acts(self):
        events = [("A", 3, 8, "shot"), ("A", 3, 9, "goal"), ("B", 3, 9, "goal")]
        self.assertEqual(goal_counts(events), (2, 2))

    def test_action_reported_late(self):
        events = [("A", 3, 9, "goal"), ("A", 3, 1, "sub_action")]
        self.assertEqual(goal_counts(iter(events)), (1, 0))

    def test_goal_reported_late(self):
        events = [("A", 3, 12, "sub_action"), ("A", 3, 9, "goal")]
        self.assertEqual(goal_counts(iter(events)), (1, 1))

    def test_same_frame_is_not_early(self):
        events = [("B", 1, 0, "goal"), ("B", 1, 0, "sub_action")]
        self.assertEqual(goal_counts(events), (1, 0))
        self.assertEqual(goal_counts(reversed(events)), (1, 0))

    def test_earliest_action_in_each_run_and_shift(self):
        events = [
            ("A", 1, 12, "sub_action"),
            ("B", 1, 6, "goal"),
            ("A", 1, 2, "goal"),
            ("A", 1, 6, "goal"),
            ("A", 1, 4, "sub_action"),
            ("A", 2, 6, "goal"),
        ]
        self.assertEqual(goal_counts(iter(events)), (4, 3))
        self.assertEqual(goal_counts(reversed(events)), (4, 3))
