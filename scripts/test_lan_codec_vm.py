import unittest

import lan_codec_vm as report


def sample(digest=None):
    origin = {
        "nar": 29,
        "nar_via_daemon": 1,
        "nar_bytes_by_nix": 12353027,
        "nar_bytes_via_daemon": 51420,
    }
    if digest is not None:
        origin["nix_paths_sha256"] = digest
    return {"upstream_gets": origin}


class RouteMeasurements(unittest.TestCase):
    def test_requests_and_bytes_split_before_median(self):
        self.assertEqual(
            report.upstream_metrics(sample()),
            [29, 12404447, 28, 12353027, 1, 51420],
        )

    def test_same_totals_do_not_imply_same_paths(self):
        cold = sample("a" * 64)
        warm = [cold, sample("b" * 64), cold]
        self.assertEqual(report.matching_trials(cold, warm), 2)
        self.assertIsNone(report.matching_trials(cold, [sample()]))
        self.assertIsNone(report.matching_trials(sample(), [sample()]))

    def test_no_direct_requests_are_not_evidence_of_repeated_paths(self):
        cold = sample("a" * 64)
        cold["upstream_gets"].update(nar=1, nar_bytes_by_nix=0)
        self.assertIsNone(report.matching_trials(cold, [cold]))


if __name__ == "__main__":
    unittest.main()
