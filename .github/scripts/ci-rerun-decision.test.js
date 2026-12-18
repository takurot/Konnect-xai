'use strict';
const test = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const {
  decide,
  recheck,
  freshnessLookup,
  isExpectedRerunRefusal,
} = require('./ci-rerun-decision.js');

const FIXTURES = path.join(__dirname, 'fixtures', 'ci-rerun');
const load = (name) => JSON.parse(fs.readFileSync(path.join(FIXTURES, name), 'utf8'));

const unassignedRun = () => load('unassigned-macos.run.json');
const unassignedJobs = () => load('unassigned-macos.jobs.json');
const forkRun = () => ({ ...load('fork-clippy-lane.run.json'), run_attempt: 1 });
const forkJobs = () => load('fork-clippy-lane.jobs.json');

const openPull = (run) => ({ pulls: [{ number: 1, state: 'open', head_sha: run.head_sha }] });

const withJob = (jobs, name, change) =>
  jobs.map((job) => (job.name === name ? { ...job, ...change } : job));

const ranAndFailed = {
  status: 'completed',
  conclusion: 'failure',
  steps: [{ number: 1, name: 'Set up job', conclusion: 'success' }, { number: 2, name: 'Test', conclusion: 'failure' }],
  runner_id: 42,
  runner_name: 'GitHub Actions 42',
};

const assertSkip = (outcome, reasonPattern) => {
  assert.equal(outcome.action, 'skip', outcome.reason);
  assert.match(outcome.reason, reasonPattern);
};

test('reruns a failed run whose only failures are macOS jobs that never got a runner', () => {
  const run = unassignedRun();
  const outcome = decide({ run, jobs: unassignedJobs(), facts: openPull(run) });
  assert.equal(outcome.action, 'rerun', outcome.reason);
  assert.deepEqual(outcome.targets.sort(), ['Check & Test (macos-latest)', 'npm launcher (macos-latest)']);
});

test('reruns an unassigned Clippy lane together with the failed Clippy aggregate', () => {
  const run = forkRun();
  const outcome = decide({ run, jobs: forkJobs(), facts: openPull(run) });
  assert.equal(outcome.action, 'rerun', outcome.reason);
  assert.deepEqual(outcome.targets.sort(), ['Clippy', 'Workspace Clippy (macos-latest)']);
});

test('skips when the Clippy aggregate failed but no job was left unstarted', () => {
  const run = forkRun();
  const jobs = withJob(forkJobs(), 'Workspace Clippy (macos-latest)', { ...ranAndFailed, conclusion: 'success' });
  assertSkip(decide({ run, jobs, facts: openPull(run) }), /no job was left without a runner/);
});

test('skips when an unstarted macOS job sits next to a job that ran and failed (fail-fast)', () => {
  const run = unassignedRun();
  const jobs = withJob(unassignedJobs(), 'Check & Test (ubuntu-latest)', ranAndFailed);
  assertSkip(decide({ run, jobs, facts: openPull(run) }), /Check & Test \(ubuntu-latest\) ran and ended failure/);
});

test('treats a cancelled job that ran steps as a real failure', () => {
  const run = unassignedRun();
  const jobs = withJob(unassignedJobs(), 'Check & Test (macos-latest)', { ...ranAndFailed, conclusion: 'cancelled' });
  assertSkip(decide({ run, jobs, facts: openPull(run) }), /Check & Test \(macos-latest\) ran and ended cancelled/);
});

const startedShapes = [
  ['ran steps without a recorded runner', { steps: [{ number: 1, name: 'Set up job', conclusion: 'cancelled' }] }],
  ['has a runner id only', { runner_id: 7 }],
  ['has a runner name only', { runner_name: 'GitHub Actions 7' }],
  ['is cancelled but not completed', { status: 'in_progress' }],
];

for (const [label, change] of startedShapes) {
  test(`treats a cancelled job that ${label} as a real failure`, () => {
    const run = unassignedRun();
    const jobs = withJob(unassignedJobs(), 'Check & Test (macos-latest)', change);
    assertSkip(decide({ run, jobs, facts: openPull(run) }), /Check & Test \(macos-latest\) ran and ended cancelled/);
  });
}

test('counts a job with a null runner_id as never started', () => {
  const run = unassignedRun();
  const jobs = withJob(unassignedJobs(), 'Check & Test (macos-latest)', { runner_id: null });
  assert.equal(decide({ run, jobs, facts: openPull(run) }).action, 'rerun');
});

test('skips while a job has not completed', () => {
  const run = unassignedRun();
  const jobs = withJob(unassignedJobs(), 'Format', { status: 'in_progress', conclusion: null });
  assertSkip(decide({ run, jobs, facts: openPull(run) }), /Format ran and ended in_progress/);
});

test('skips a run cancelled by a newer push', () => {
  const run = { ...unassignedRun(), conclusion: 'cancelled' };
  const jobs = withJob(unassignedJobs(), 'Check & Test (ubuntu-latest)', { ...ranAndFailed, conclusion: 'cancelled' });
  assertSkip(decide({ run, jobs, facts: openPull(run) }), /run concluded cancelled/);
});

test('skips a manually cancelled run even when its jobs never started', () => {
  const run = { ...unassignedRun(), conclusion: 'cancelled' };
  assertSkip(decide({ run, jobs: unassignedJobs(), facts: openPull(run) }), /run concluded cancelled/);
});

test('allows the second automatic rerun and stops at attempt 3', () => {
  const second = { ...unassignedRun(), run_attempt: 2 };
  assert.equal(decide({ run: second, jobs: unassignedJobs(), facts: openPull(second) }).action, 'rerun');
  const third = { ...unassignedRun(), run_attempt: 3 };
  assertSkip(decide({ run: third, jobs: unassignedJobs(), facts: openPull(third) }), /attempt 3 reached the limit/);
});

test('skips the recorded fork run, which was already on attempt 5', () => {
  const run = load('fork-clippy-lane.run.json');
  assertSkip(decide({ run, jobs: forkJobs(), facts: openPull(run) }), /attempt 5 reached the limit/);
});

test('skips when the PR head has moved past the run', () => {
  const run = unassignedRun();
  const facts = { pulls: [{ number: 239, state: 'open', head_sha: 'f'.repeat(40) }] };
  assertSkip(decide({ run, jobs: unassignedJobs(), facts }), /stale/);
});

test('skips when the PR is closed', () => {
  const run = unassignedRun();
  const facts = { pulls: [{ number: 239, state: 'closed', head_sha: run.head_sha }] };
  const outcome = decide({ run, jobs: unassignedJobs(), facts });
  assertSkip(outcome, /#239 is closed/);
  assert.deepEqual(outcome.targets.sort(), ['Check & Test (macos-latest)', 'npm launcher (macos-latest)']);
});

test('looks up a same-repository PR by the number in pull_requests', () => {
  assert.deepEqual(freshnessLookup(unassignedRun()), { kind: 'pull', number: 239 });
});

test('looks up a fork PR by its head owner and branch because pull_requests is empty', () => {
  assert.deepEqual(freshnessLookup(forkRun()), { kind: 'fork-pulls', head: 'fork-owner:fork-branch' });
});

test('skips a fork run when no open PR or several open PRs match its head', () => {
  const run = forkRun();
  assertSkip(decide({ run, jobs: forkJobs(), facts: { pulls: [] } }), /found 0 open PRs/);
  const two = { pulls: [1, 2].map((number) => ({ number, state: 'open', head_sha: run.head_sha })) };
  assertSkip(decide({ run, jobs: forkJobs(), facts: two }), /found 2 open PRs/);
});

test('skips a same-repository PR run whose pull_requests is empty', () => {
  const run = { ...unassignedRun(), pull_requests: [] };
  assert.equal(freshnessLookup(run), null);
  assertSkip(decide({ run, jobs: unassignedJobs(), facts: null }), /freshness could not be determined/);
});

test('skips scheduled runs', () => {
  const run = { ...unassignedRun(), event: 'schedule', pull_requests: [] };
  assert.equal(freshnessLookup(run), null);
  assertSkip(decide({ run, jobs: unassignedJobs(), facts: null }), /event schedule is not eligible/);
});

test('skips runs of other workflows', () => {
  const run = { ...unassignedRun(), path: '.github/workflows/release.yml' };
  assertSkip(decide({ run, jobs: unassignedJobs(), facts: openPull(run) }), /not the CI workflow/);
});

test('reruns a push to main only while main still points at the run commit', () => {
  const run = { ...unassignedRun(), event: 'push', head_branch: 'main', pull_requests: [] };
  assert.deepEqual(freshnessLookup(run), { kind: 'branch', branch: 'main' });
  assert.equal(decide({ run, jobs: unassignedJobs(), facts: { branchSha: run.head_sha } }).action, 'rerun');
  assertSkip(decide({ run, jobs: unassignedJobs(), facts: { branchSha: 'f'.repeat(40) } }), /stale/);
});

test('skips a push run that is not on main', () => {
  const run = { ...unassignedRun(), event: 'push', head_branch: 'feature', pull_requests: [] };
  assert.equal(freshnessLookup(run), null);
  assertSkip(decide({ run, jobs: unassignedJobs(), facts: null }), /freshness could not be determined/);
});

test('recheck reruns only when the run is unchanged and its head is still current', () => {
  const original = unassignedRun();
  assert.equal(recheck({ original, latest: original, facts: openPull(original) }).action, 'rerun');
  assertSkip(
    recheck({ original, latest: { ...original, status: 'queued' }, facts: openPull(original) }),
    /status is now queued/,
  );
  assertSkip(
    recheck({ original, latest: { ...original, run_attempt: 2 }, facts: openPull(original) }),
    /attempt changed from 1 to 2/,
  );
  const moved = { pulls: [{ number: 239, state: 'open', head_sha: 'f'.repeat(40) }] };
  assertSkip(recheck({ original, latest: original, facts: moved }), /stale/);
});

test('recognizes a rerun refused because the run is already running', () => {
  assert.equal(isExpectedRerunRefusal({ status: 403, message: 'This workflow is already running' }), true);
  assert.equal(isExpectedRerunRefusal({ status: 409, message: 'This workflow is already running' }), true);
  assert.equal(isExpectedRerunRefusal({ status: 403, message: 'Resource not accessible by integration' }), false);
  assert.equal(isExpectedRerunRefusal({ status: 500, message: 'already running' }), false);
});
