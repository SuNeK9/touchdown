import unittest
from datetime import date, datetime, timedelta, timezone

from rain import daily_totals


LEAP = datetime(2024, 2, 29, tzinfo=timezone.utc)
HOUR = timedelta(hours=1)


def day(station, start=LEAP, amount=1):
    return [(station, start + h * HOUR, amount) for h in range(1, 25)]


class DailyTotals(unittest.TestCase):
    def test_empty_and_short(self):
        self.assertEqual(daily_totals([]), {})
        self.assertEqual(daily_totals(day("Pier")[:-1]), {})

    def test_inclusive_query_returns_twenty_five_readings(self):
        rows = [("Pier", LEAP, 300)] + day("Pier")
        rows[-1] = ("Pier", LEAP + 24 * HOUR, 9)
        self.assertEqual(daily_totals(rows), {("Pier", date(2024, 2, 29)): 32})

    def test_dry_day_survives_repeated_readings(self):
        rows = day("Hill", amount=0)
        self.assertEqual(daily_totals(rows + rows), {("Hill", LEAP.date()): 0})

    def test_duplicate_cannot_fill_a_gap(self):
        rows = day("Pier")
        rows[8] = rows[9]
        self.assertEqual(daily_totals(rows), {})

    def test_same_instant_different_offset(self):
        east = timezone(timedelta(hours=5, minutes=30))
        rows = day("Pier")
        local = [(s, t.astimezone(east), v) for s, t, v in rows]
        self.assertEqual(daily_totals(local + rows[-1:]), {("Pier", LEAP.date()): 24})

    def test_midnight_conflict_only_invalidates_the_preceding_station_day(self):
        midnight = LEAP + 24 * HOUR
        rows = day("A") + day("B", amount=2) + day("A", midnight, 3)
        west = timezone(timedelta(hours=-4))
        conflict = ("A", midnight.astimezone(west), 0)
        expected = {("B", date(2024, 2, 29)): 48, ("A", date(2024, 3, 1)): 72}
        for feed in (rows + [conflict, rows[23]], [conflict] + rows, rows + [conflict]):
            self.assertEqual(daily_totals(iter(feed)), expected)

    def test_one_shot_across_new_year(self):
        start = datetime(2025, 12, 31, tzinfo=timezone.utc)
        rows = day("A", start, 2) + day("A", start + 24 * HOUR, 4)
        self.assertEqual(
            daily_totals(reversed(rows)),
            {("A", date(2025, 12, 31)): 48, ("A", date(2026, 1, 1)): 96},
        )


if __name__ == "__main__":
    unittest.main()
