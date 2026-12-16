import unittest
from cdn_fixed import latency_metrics


class LatencyMetricsTest(unittest.TestCase):
    def test_perfect_cadence_measures_latency_and_held_picture_age(self):
        rows = [[i * 1000 / 30 + 50, i, 50] for i in range(90)]
        calls = [(i, i * 1000 / 30 + 48) for i in range(90)]
        m = latency_metrics(rows, 1, 1, calls)
        self.assertEqual(m["latencyP50Ms"], 50)
        self.assertEqual(m["latencyP95Ms"], 50)
        self.assertEqual(m["decodeToDrawP95Ms"], 2)
        self.assertEqual(m["freshTimePercent"], 100)
        self.assertAlmostEqual(m["pictureAgeP50Ms"], 66.67, places=2)
        self.assertAlmostEqual(m["pictureAgeP95Ms"], 81.67, places=2)
        self.assertEqual(m["deadlineDeliveryPercent"]["200"], 100)

    def test_a_frozen_picture_cannot_win_by_dropping_slow_frames(self):
        rows = [[900, 24, 100]]
        m = latency_metrics(rows, 1, 1)
        self.assertIsNone(m["latencyP95Ms"])
        self.assertEqual(m["freshTimePercent"], 0)
        self.assertEqual(m["pictureAgeP50Ms"], 700)
        self.assertEqual(m["pictureAgeP95Ms"], 1150)
        self.assertEqual(m["noPicturePercent"], 0)

    def test_empty_and_late_start_count_no_picture_as_stale(self):
        m = latency_metrics([], 1, 1)
        self.assertEqual(m["freshTimePercent"], 0)
        self.assertEqual(m["noPicturePercent"], 100)
        self.assertIsNone(m["pictureAgeP95Ms"])
        m = latency_metrics([[1500, 42, 100]], 1, 1)
        self.assertEqual(m["freshTimePercent"], 10)
        self.assertEqual(m["noPicturePercent"], 50)
        self.assertIsNone(m["pictureAgeP95Ms"])
        self.assertEqual(m["pictureAgeP50Ms"], 600)

    def test_drain_frames_do_not_extend_freshness_window(self):
        rows = [[1050, 30, 50], [2200, 59, 2200 - 59 * 1000 / 30]]
        m = latency_metrics(rows, 1, 1)
        self.assertEqual(m["freshTimePercent"], 15)
        self.assertEqual(m["noPicturePercent"], 5)
        self.assertAlmostEqual(m["latencyP95Ms"], 233.33, places=2)
        self.assertEqual(m["deadlineDeliveryPercent"]["200"], 3.33)
        self.assertEqual(m["deadlineDeliveryPercent"]["400"], 6.67)


if __name__ == "__main__":
    unittest.main()
