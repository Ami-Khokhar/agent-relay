import os
from pathlib import Path
import tempfile
import time
import unittest

from helper import PYTHON, Relay

CALM = {'level': '0', 'free': '60', 'swap': 'total = 2048.00M  used = 100.00M  free = 1948.00M  (encrypted)',
        'heat': 'Note: No thermal warning level has been recorded', 'celsius': '{"temp": {"cpu_temp_avg": 43.5}}'}
PROBE = '''#!/bin/sh
cd "{folder}"
case "$(basename "$0") $2" in
  *vm.memory_pressure) name=level ;;
  *kern.memorystatus_level) name=free ;;
  *vm.swapusage) name=swap ;;
  pmset*) name=heat ;;
  *) name=celsius ;;
esac
answer=$name
mv "once-$name" "spent-$name" 2>/dev/null && answer="spent-$name"
echo "$name $(cat $answer)" >> calls
cat $answer
'''


class Pressure(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name).resolve()
        self.report()
        for name in ('sysctl', 'pmset', 'reader'):
            probe = self.folder / name
            probe.write_text(PROBE.format(folder=self.folder))
            probe.chmod(0o755)
        self.probes = {'AGENT_RELAY_SYSCTL': self.folder / 'sysctl', 'AGENT_RELAY_PMSET': self.folder / 'pmset',
                       'AGENT_RELAY_TEMP_READER': f"{self.folder / 'reader'} pipe -s 1", 'AGENT_RELAY_TEMP_WARN_C': '75'}

    def report(self, **changed):
        for name, text in {**CALM, **changed}.items():
            (self.folder / name).write_text(text + '\n')

    def start(self, **env):
        relay = Relay([{'id': 'slow', 'command': PYTHON, 'args': ['-c', 'import time; time.sleep(30)']},
                       {'id': 'quick', 'command': PYTHON, 'args': ['-c', 'print(1)']}], env={**self.probes, **env})
        self.addCleanup(relay.close)
        return relay

    def calls(self, text=''):
        path = self.folder / 'calls'
        return sum(line.startswith(text) for line in path.read_text().splitlines()) if path.exists() else 0

    def until(self, condition):
        deadline = time.monotonic() + 10
        while not condition():
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.02)

    def submit(self, relay, agent, **fields):
        return relay.request('POST', '/v1/workflows', {'steps': [{'id': 'only', 'agentId': agent, 'input': 'x'}], **fields})

    def status(self, relay, run):
        return relay.request('GET', f"/v1/workflows/{run['id']}")[1]['status']

    def test_the_reading_names_each_cause_and_what_the_computer_cannot_tell(self):
        relay = self.start()

        def reading(**changed):
            self.report(**changed)
            answer = relay.request('GET', '/v1/pressure')[1]
            return answer['verdict'], answer['reasons'], answer
        verdict, reasons, calm = reading()
        self.assertEqual((verdict, reasons, calm['temperatureC'], calm['temperatureReason']), ('ok', [], 43.5, None))
        self.assertEqual(calm['memory'], {'pressureLevel': 'normal', 'freePercent': 60})
        for changed, verdict, reason in (
                ({'level': '1'}, 'warn', 'the kernel reports memory pressure warning'),
                ({'level': '2'}, 'critical', 'the kernel reports critical memory pressure'),
                ({'swap': 'total = 2048.00M  used = 2000.00M  free = 48.00M'}, 'critical', 'swap is 98% used'),
                ({'heat': 'CPU_Speed_Limit = 30'}, 'critical', 'CPU is throttled to 30% of its speed'),
                ({'celsius': '{"temp": {"cpu_temp_avg": 76.5}}'}, 'warn', 'CPU temperature is 76.5C')):
            with self.subTest(reason=reason):
                self.assertEqual(reading(**changed)[:2], (verdict, [reason]))
        unreadable = reading(celsius='not json')[2]
        self.assertIsNone(unreadable['temperatureC'])
        self.assertIn('did not answer', unreadable['temperatureReason'])

        blind = self.start(AGENT_RELAY_SYSCTL=self.folder / 'missing', AGENT_RELAY_PMSET='')
        answer = blind.request('GET', '/v1/pressure')[1]
        self.assertEqual((answer['verdict'], answer['memory']['pressureLevel'], answer['swap']['usedBytes'],
                          answer['thermal']['speedLimitPercent']), ('ok', None, None, None))

    def test_a_probe_that_a_worker_left_on_the_path_never_runs(self):
        relay = self.start(**dict.fromkeys(self.probes), PATH=f"{self.folder}:{os.environ['PATH']}")
        self.assertEqual(relay.request('GET', '/v1/pressure')[0], 200)
        self.assertEqual(self.calls(), 0)

    def test_a_busy_computer_refuses_a_new_run_but_answers_a_replay_and_lets_a_warning_pass(self):
        relay = self.start()
        kept = self.submit(relay, 'quick', requestId='kept')[1]
        self.report(level='2')
        status, refused = self.submit(relay, 'quick')
        self.assertEqual((status, refused['error'], refused['pressure']['verdict']), (503, 'device_pressure', 'critical'))
        self.assertIn('the kernel reports critical memory pressure', refused['message'])
        status, replay = self.submit(relay, 'quick', requestId='kept')
        self.assertEqual((status, replay['id']), (200, kept['id']))
        self.report(level='1')
        self.assertEqual(self.submit(relay, 'quick')[0], 202)
        strict = self.start(A2A_RELAY_ADMIT_BELOW='warn')
        self.assertEqual(self.submit(strict, 'quick')[1]['pressure']['admitBelow'], 'warn')

    def test_the_guard_looks_only_while_a_run_is_active_and_one_spike_stops_nothing(self):
        relay = self.start(AGENT_RELAY_PRESSURE_INTERVAL_MS=500)
        time.sleep(1.2)
        self.assertEqual(self.calls(), 0)
        run = self.submit(relay, 'slow')[1]
        self.until(lambda: self.status(relay, run) == 'running')
        (self.folder / 'spike').write_text('2\n')
        (self.folder / 'spike').rename(self.folder / 'once-level')
        self.until(lambda: self.calls('level 2'))
        calm = self.calls('level 0')
        self.until(lambda: self.calls('level 0') > calm + 1)
        self.assertEqual(self.status(relay, run), 'running')

    def test_the_log_says_when_and_names_what_a_pressure_stop_and_a_shutdown_ended(self):
        relay = self.start(AGENT_RELAY_PRESSURE_INTERVAL_MS=50, AGENT_RELAY_PRESSURE_HOLD_MS='0')
        run = self.submit(relay, 'slow')[1]
        self.until(lambda: self.status(relay, run) == 'running')
        self.report(level='2')
        self.until(lambda: self.status(relay, run) == 'cancelled')
        task = relay.submit(agentId='slow', input='x')[1]['id']
        self.until(lambda: [found['id'] for found in relay.request('GET', '/v1/tasks?status=running')[1]['tasks']] == [task])
        relay.stop()
        times, messages = zip(*(line.split(' relay: ', 1) for line in relay.output().splitlines()))
        for moment in times:
            self.assertRegex(moment, r'^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\+00:00$')
        self.assertEqual(messages, (f'listening at {relay.base} (registry: {relay.config}, state folder: {relay.state})',
                                    f'device pressure critical: stopped 1 workflow run(s) ["{run["id"]}"]',
                                    f'stopped by SIGTERM with 1 unfinished task(s) ["{task}"]'))

    def test_the_guard_can_be_turned_off(self):
        relay = self.start(AGENT_RELAY_PRESSURE_GUARD='', A2A_RELAY_PRESSURE_GUARD='0', AGENT_RELAY_PRESSURE_INTERVAL_MS=50,
                           AGENT_RELAY_PRESSURE_HOLD_MS='0')
        self.assertFalse(relay.request('GET', '/v1/pressure')[1]['guard']['enabled'])
        run = self.submit(relay, 'slow')[1]
        self.report(level='2')
        time.sleep(.6)
        self.assertEqual(self.status(relay, run), 'running')

    def test_a_setting_that_makes_no_sense_stops_the_start_and_is_named(self):
        for name, value, reason in (
                ('AGENT_RELAY_ADMIT_BELOW', 'sometimes', 'must be one of ok, warn or critical'),
                ('AGENT_RELAY_PRESSURE_HOLD_MS', '-1', 'must be a non-negative integer'),
                ('AGENT_RELAY_TEMP_WARN_C', 'nan', 'must be a finite number')):
            with self.subTest(setting=name), self.assertRaisesRegex(RuntimeError, f'{name} {reason}'):
                self.start(**{name: value})


if __name__ == '__main__':
    unittest.main()
