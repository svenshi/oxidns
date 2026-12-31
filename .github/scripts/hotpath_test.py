# SPDX-FileCopyrightText: 2026 Sven Shi
# SPDX-License-Identifier: GPL-3.0-or-later

import copy
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import hotpath


def raw(kind='native', iterations=10):
    routine = {'name': hotpath.ROUTINE, 'calls': iterations, 'sampled_calls': iterations,
               'total': '1.25 µs'}
    return {
        'version': 'test-version',
        'meta': {'run': kind, 'rustc': 'test-rustc', 'os': 'linux-x86_64',
                 'criterion': {'benchmark': 'group/test', 'iterations': iterations, 'version': '0.8'}},
        'functions_timing': {'data': [
            {'name': 'hotpath::criterion::bench', 'calls': 1, 'total': '90 s'}, routine]},
        'functions_alloc': {'description': 'Cumulative allocation bytes during each function call (including nested calls).',
                            'data': [{**routine, 'total': '2 KB'}]},
        'functions_icount': {'tool': 'callgrind-3.26.0', 'data': [{**routine, 'total': '12,345'}]},
    }


def combined():
    return hotpath.combine(raw(), raw('callgrind'), case={'benchmark': 'case', 'id': 'group/test'},
                           target='suite', iterations=10,
                           provenance={'fixture_sha256': 'fixture', 'profile': 'hotpath', 'features': 'test'})


class ReportTest(unittest.TestCase):
    def test_runner_build_rollout_does_not_invalidate_baseline(self):
        current, baseline = combined(), combined()
        current['provenance']['runner_image'] = {'ImageOS': 'ubuntu24', 'ImageVersion': 'new'}
        baseline['provenance']['runner_image'] = {'ImageOS': 'ubuntu24', 'ImageVersion': 'old'}
        self.assertIsNone(hotpath.compatibility(current, baseline))
        baseline['provenance']['runner_image']['ImageOS'] = 'ubuntu22'
        self.assertEqual(hotpath.compatibility(current, baseline), 'runner OS image changed')

    def test_normalize_routine_not_outer_bench_or_rounded_average(self):
        result = hotpath.metrics(combined())
        self.assertEqual(result['ns_per_op'], 125)
        self.assertEqual(result['allocated_bytes_per_op'], 204.8)
        self.assertEqual(result['instructions_per_op'], 1234.5)

    def test_reject_stale_wrong_and_sampled_reports(self):
        for metadata in [
            {'benchmark': 'wrong', 'iterations': 10},
            {'benchmark': 'group/test', 'iterations': 9},
        ]:
            report = raw()
            report['meta']['criterion'] = metadata
            with self.assertRaises(ValueError):
                hotpath.validate(report, 'group/test', 10, 'native')
        report = raw()
        report['functions_timing']['data'][1]['sampled_calls'] = 1
        with self.assertRaises(ValueError):
            hotpath.validate(report, 'group/test', 10, 'native')

    def test_validate_legacy_criterion_metadata(self):
        report = raw()
        del report['meta']['criterion']
        report['user_metadata'] = {'criterion_benchmark': 'group/test', 'criterion_iterations': '10'}
        hotpath.validate(report, 'group/test', 10, 'native')

    def test_missing_or_duplicate_routine_is_an_error(self):
        for rows in ([], [raw()['functions_alloc']['data'][0]] * 2):
            report = raw()
            report['functions_alloc']['data'] = rows
            with self.assertRaises(ValueError):
                hotpath.validate(report, 'group/test', 10, 'native')

    def test_exclusive_allocation_is_not_misreported_as_total(self):
        report = raw()
        report['functions_alloc']['description'] = 'Exclusive allocation bytes by each function'
        with self.assertRaises(ValueError):
            hotpath.validate(report, 'group/test', 10, 'native')

    def test_old_cloud_artifact_is_not_a_comparison_baseline(self):
        self.assertEqual(hotpath.compatibility(combined(), raw()), 'baseline report format changed')

    def test_broken_baseline_does_not_hide_current_results(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            current, baseline = directory / 'head', directory / 'base'
            current.mkdir()
            baseline.mkdir()
            (current / 'case.json').write_text(json.dumps(combined()))
            (baseline / 'case.json').write_text('{truncated')
            summary = hotpath.summarize(current, baseline)
            self.assertIn('invalid baseline report', summary)
            self.assertIn('125.00', summary)
            broken = combined()
            broken['native']['functions_timing']['data'][1]['total'] = 'invalid unit'
            (baseline / 'case.json').write_text(json.dumps(broken))
            self.assertIn('invalid baseline report', hotpath.summarize(current, baseline))

    def test_reject_mismatched_native_and_callgrind_builds(self):
        for field in ['rustc', 'os']:
            counted = raw('callgrind')
            counted['meta'][field] = 'other'
            with self.assertRaises(ValueError):
                hotpath.combine(raw(), counted, case={'id': 'group/test', 'benchmark': 'case'},
                                target='suite', iterations=10, provenance={})

    def test_native_only_has_no_fabricated_instruction_count(self):
        report = combined()
        report['callgrind'] = None
        self.assertIsNone(hotpath.metrics(report)['instructions_per_op'])
        self.assertIsNotNone(hotpath.compatibility(report, combined()))

    def test_changed_fixture_tool_or_iterations_is_not_comparable(self):
        for field in ('fixture_sha256', 'profile', 'features'):
            current = combined()
            current['provenance'][field] = 'changed'
            self.assertIsNotNone(hotpath.compatibility(current, combined()))
        current = combined()
        current['iterations'] = 20
        self.assertIsNotNone(hotpath.compatibility(current, combined()))
        current = combined()
        current['callgrind']['functions_icount']['tool'] = 'callgrind-other'
        self.assertIsNotNone(hotpath.compatibility(current, combined()))

    def test_summary_compares_instructions_and_escapes_table_cells(self):
        with tempfile.TemporaryDirectory() as temporary:
            current, baseline = Path(temporary) / 'head', Path(temporary) / 'base'
            current.mkdir()
            baseline.mkdir()
            previous = combined()
            changed = copy.deepcopy(previous)
            changed['native']['version'] = changed['callgrind']['version'] = 'new-version'
            changed['callgrind']['functions_icount']['data'][0]['total'] = '24,690'
            (baseline / 'case.json').write_text(json.dumps(previous))
            (current / 'case.json').write_text(json.dumps(changed))
            summary = hotpath.summarize(current, baseline)
            self.assertIn('+100.00%', summary)
            self.assertIn('125.00', summary)
            changed['provenance']['fixture_sha256'] = 'changed'
            (current / 'case.json').write_text(json.dumps(changed))
            self.assertIn('fixture_sha256 changed', hotpath.summarize(current, baseline))
        self.assertEqual(hotpath.cell('x|y\nz'), 'x&#124;y z')

    def test_invalid_units_are_rejected(self):
        for value in ('nan', '-1 B', '2 fortnight', 'inf ns'):
            with self.assertRaises(ValueError):
                hotpath.quantity(value, {'B': 1, 'ns': 1})


class CatalogTest(unittest.TestCase):
    def test_core_is_nonempty_subset_and_all_cases_are_unique(self):
        core = hotpath.catalog()
        all_cases = hotpath.catalog('all')
        core_ids = {case['id'] for suite in core for case in suite['cases']}
        all_ids = {case['id'] for suite in all_cases for case in suite['cases']}
        self.assertTrue(core_ids < all_ids)

    def test_reject_unsafe_names_duplicates_and_invalid_iteration_budgets(self):
        catalog = [{'target': 'suite', 'iterations': 10, 'cases': [
            {'benchmark': 'case', 'id': 'group/test', 'tier': 'core'}]}]
        broken = []
        for field, value in [('benchmark', '../case'), ('id', 'group/"unsafe"'),
                             ('iterations', 0), ('tier', 'unknown'), ('measurement', 'unknown')]:
            item = copy.deepcopy(catalog)
            item[0]['cases'][0][field] = value
            broken.append(item)
        item = copy.deepcopy(catalog)
        item[0]['cases'].append(copy.deepcopy(item[0]['cases'][0]))
        broken.append(item)
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / 'catalog.json'
            for item in broken:
                path.write_text(json.dumps(item))
                with self.assertRaises(ValueError):
                    hotpath.catalog(path=path)


class GateTest(unittest.TestCase):
    def test_pr_requires_the_exact_target_revision(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            head, base = root / 'head', root / 'base'
            head.mkdir()
            base.mkdir()
            previous, current = combined(), combined()
            previous['provenance']['revision'] = 'a' * 40
            current['provenance']['revision'] = 'b' * 40
            (base / 'case.json').write_text(json.dumps(previous))
            (head / 'case.json').write_text(json.dumps(current))
            assessment = hotpath.assess(head, base, baseline_branch='v1.8.0', expected_revision='c' * 40)
            self.assertEqual(assessment['status'], 'skipped')
            self.assertEqual(assessment['rows'][0]['reason'], 'baseline revision changed')
            assessment = hotpath.assess(head, base, baseline_branch='v1.8.0', expected_revision='a' * 40)
            self.assertEqual(assessment['status'], 'passed')
            self.assertIn('Baseline branch: `v1.8.0`', hotpath.render(assessment))

    def test_threshold_boundaries_and_zero_baseline(self):
        rule = {'percent': 3, 'absolute': 0}
        self.assertEqual(hotpath.change(103, 100, rule)['status'], 'stable')
        self.assertEqual(hotpath.change(104, 100, rule)['status'], 'regression')
        self.assertEqual(hotpath.change(96, 100, rule)['status'], 'improvement')
        allocation = {'percent': 20, 'absolute': 16}
        self.assertEqual(hotpath.change(16, 0, allocation)['status'], 'stable')
        self.assertEqual(hotpath.change(17, 0, allocation)['status'], 'regression')
        self.assertEqual(hotpath.change(0, 0, allocation)['status'], 'stable')
        self.assertEqual(hotpath.change(110, 90, allocation)['status'], 'regression')

    def test_timing_never_gates_and_regression_beats_improvement(self):
        with tempfile.TemporaryDirectory() as temporary:
            current, baseline = Path(temporary) / 'head', Path(temporary) / 'base'
            current.mkdir()
            baseline.mkdir()
            previous = combined()
            changed = copy.deepcopy(previous)
            changed['native']['functions_timing']['data'][1]['total'] = '99 s'
            (baseline / 'case.json').write_text(json.dumps(previous))
            (current / 'case.json').write_text(json.dumps(changed))
            self.assertEqual(hotpath.assess(current, baseline)['status'], 'passed')
            changed['callgrind']['functions_icount']['data'][0]['total'] = '24,690'
            changed['native']['functions_alloc']['data'][0]['total'] = '0 B'
            (current / 'case.json').write_text(json.dumps(changed))
            assessment = hotpath.assess(current, baseline)
            self.assertEqual(assessment['status'], 'regressed')
            self.assertEqual(assessment['counts']['regression'], 1)
            summary = hotpath.render(assessment)
            self.assertIn('🔴 ↑ +100.00%', summary)
            self.assertIn('🟢 ↓ -100.00%', summary)
            self.assertEqual(hotpath.assess(current)['status'], 'skipped')

    def test_empty_results_fail_and_invalid_policy_is_rejected(self):
        with tempfile.TemporaryDirectory() as temporary:
            self.assertEqual(hotpath.assess(Path(temporary))['status'], 'failed')
        for bad in (float('nan'), float('inf'), -1, True, '3'):
            rules = hotpath.policy()
            rules['instructions_per_op']['percent'] = bad
            with self.assertRaises(ValueError):
                hotpath.validate_policy(rules)

    def test_cli_succeeds_and_preserves_report_on_regression(self):
        import subprocess
        import sys
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            head, base = root / 'head', root / 'base'
            head.mkdir()
            base.mkdir()
            old = combined()
            changed = copy.deepcopy(old)
            changed['callgrind']['functions_icount']['data'][0]['total'] = '24,690'
            (base / 'case.json').write_text(json.dumps(old))
            (head / 'case.json').write_text(json.dumps(changed))
            output = root / 'gate/result.json'
            result = subprocess.run([sys.executable, hotpath.__file__, 'gate', str(head),
                                     '--baseline', str(base), '--output', str(output)],
                                    text=True, capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            assessment = json.loads(output.read_text())
            self.assertEqual(assessment['status'], 'regressed')
            self.assertEqual(assessment['counts']['regression'], 1)
            self.assertIn('⚠️ Performance regressions detected', result.stdout)
            self.assertIn('🔴 ↑ +100.00%', result.stdout)

    def test_cli_fails_on_missing_or_invalid_current_reports(self):
        import sys
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            head = root / 'head'
            head.mkdir()
            output = root / 'gate/result.json'
            command = [sys.executable, hotpath.__file__, 'gate', str(head), '--output', str(output)]
            result = subprocess.run(command, text=True, capture_output=True)
            self.assertEqual(result.returncode, 1)
            self.assertEqual(json.loads(output.read_text())['status'], 'failed')
            invalid = combined()
            invalid['native']['functions_timing']['data'][1]['calls'] = 0
            (head / 'case.json').write_text(json.dumps(invalid))
            result = subprocess.run(command, text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('incomplete or sampled routine measurements', result.stderr)


class BaselineDownloadTest(unittest.TestCase):
    def test_pr_remeasures_base_when_compiler_changes(self):
        revision = 'a' * 40
        history = [{'databaseId': 5, 'event': 'push', 'headBranch': 'main', 'headSha': revision}]

        def download(command, **kwargs):
            root = Path(command[command.index('--dir') + 1])
            (root / 'case.json').write_text(json.dumps(combined()))
            return subprocess.CompletedProcess(command, 0)

        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / 'baseline'
            with patch.object(hotpath.subprocess, 'check_output', side_effect=[
                    'rustc 1.101.0', json.dumps(history)]):
                with patch.object(hotpath.subprocess, 'run', side_effect=download):
                    hotpath.download_baseline('main', 'suite', output, revision)
            self.assertFalse(output.exists())

    def test_skip_pr_and_partial_download_then_use_scheduled_baseline(self):
        history = [
            {'databaseId': 30, 'event': 'pull_request'},
            {'databaseId': 20, 'event': 'workflow_dispatch'},
            {'databaseId': 10, 'event': 'schedule'},
            {'databaseId': 5, 'event': 'push'},
        ]
        history = [{**candidate, 'headBranch': 'main', 'headSha': 'a' * 40} for candidate in history]
        attempts = []

        def download(command, **kwargs):
            run_id = command[3]
            attempts.append(run_id)
            root = Path(command[command.index('--dir') + 1])
            if run_id == '20':
                (root / 'partial.json').write_text('{}')
                return subprocess.CompletedProcess(command, 1)
            (root / 'codec.json').write_text('{}')
            return subprocess.CompletedProcess(command, 0)

        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / 'baseline'
            with patch.object(hotpath.subprocess, 'check_output', return_value=json.dumps(history)) as query:
                with patch.object(hotpath.subprocess, 'run', side_effect=download):
                    hotpath.download_baseline('main', 'message_codec', output)
            command = query.call_args.args[0]
            self.assertEqual(command[command.index('--branch') + 1], 'main')
            self.assertNotIn('--commit', command)
            self.assertEqual(attempts, ['20', '10'])
            self.assertEqual([path.name for path in output.iterdir()], ['codec.json'])

    def test_pr_never_downloads_a_different_branch_or_revision(self):
        revision = 'a' * 40
        history = [
            {'databaseId': 30, 'event': 'push', 'headBranch': 'main', 'headSha': revision},
            {'databaseId': 20, 'event': 'push', 'headBranch': 'v1.8.0', 'headSha': 'b' * 40},
            {'databaseId': 10, 'event': 'pull_request', 'headBranch': 'v1.8.0', 'headSha': revision},
            {'databaseId': 5, 'event': 'workflow_dispatch', 'headBranch': 'v1.8.0', 'headSha': revision},
        ]

        def download(command, **kwargs):
            root = Path(command[command.index('--dir') + 1])
            (root / 'codec.json').write_text(json.dumps(combined()))
            return subprocess.CompletedProcess(command, 0)

        with tempfile.TemporaryDirectory() as temporary:
            output = Path(temporary) / 'baseline'
            with patch.object(hotpath.subprocess, 'check_output', side_effect=[
                    'rustc test-rustc', json.dumps(history)]) as query:
                with patch.object(hotpath.subprocess, 'run', side_effect=download) as fetch:
                    hotpath.download_baseline('v1.8.0', 'message_codec', output, revision)
            command = query.call_args.args[0]
            self.assertEqual(command[command.index('--branch') + 1], 'v1.8.0')
            self.assertEqual(command[command.index('--commit') + 1], revision)
            fetch.assert_called_once()
            self.assertEqual(fetch.call_args.args[0][3], '5')
            self.assertTrue((output / 'codec.json').is_file())

            with patch.object(hotpath.subprocess, 'check_output', side_effect=[
                    'rustc test-rustc', json.dumps(history[:-1])]):
                with patch.object(hotpath.subprocess, 'run') as fetch:
                    missing = Path(temporary) / 'missing'
                    hotpath.download_baseline('v1.8.0', 'message_codec', missing, revision)
            fetch.assert_not_called()
            self.assertFalse(missing.exists())


if __name__ == '__main__':
    unittest.main()
