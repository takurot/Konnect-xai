'use strict';

const CI_WORKFLOW_PATH = '.github/workflows/ci.yml';
const ELIGIBLE_EVENTS = new Set(['pull_request', 'push']);
const MAX_ATTEMPT = 3;
const PUSH_BRANCH = 'main';
// Jobs that only summarize other jobs; they fail whenever a lane they need never ran.
const AGGREGATE_JOBS = new Set(['Clippy']);
const PASSING = new Set(['success', 'skipped']);

const skip = (reason) => ({ action: 'skip', reason, targets: [] });

function neverStarted(job) {
  return (
    job.status === 'completed' &&
    job.conclusion === 'cancelled' &&
    (job.steps ?? []).length === 0 &&
    !job.runner_id &&
    !job.runner_name
  );
}

function freshnessLookup(run) {
  if (run.event === 'push') {
    return run.head_branch === PUSH_BRANCH ? { kind: 'branch', branch: PUSH_BRANCH } : null;
  }
  if (run.event !== 'pull_request') return null;
  const fork = run.head_repository?.full_name !== run.repository?.full_name;
  if (fork) {
    const owner = run.head_repository?.owner?.login;
    return owner && run.head_branch ? { kind: 'fork-pulls', head: `${owner}:${run.head_branch}` } : null;
  }
  const number = run.pull_requests?.[0]?.number;
  return number ? { kind: 'pull', number } : null;
}

function freshness(run, facts) {
  if (!facts || !freshnessLookup(run)) return skip('head freshness could not be determined');
  if (run.event === 'push') {
    if (!facts.branchSha) return skip('head freshness could not be determined');
    return facts.branchSha === run.head_sha
      ? null
      : skip(`stale head: ${PUSH_BRANCH} is at ${facts.branchSha}, run built ${run.head_sha}`);
  }
  const pulls = facts.pulls ?? [];
  if (pulls.length !== 1) return skip(`found ${pulls.length} open PRs for the run head; need exactly one`);
  const [pull] = pulls;
  if (pull.state !== 'open') return skip(`PR #${pull.number} is ${pull.state}`);
  return pull.head_sha === run.head_sha
    ? null
    : skip(`stale head: PR #${pull.number} is at ${pull.head_sha}, run built ${run.head_sha}`);
}

function decide({ run, jobs, facts }) {
  if (run.path !== CI_WORKFLOW_PATH) return skip(`${run.path} is not the CI workflow`);
  if (!ELIGIBLE_EVENTS.has(run.event)) return skip(`event ${run.event} is not eligible`);
  if (run.conclusion !== 'failure') return skip(`run concluded ${run.conclusion}`);
  if (run.run_attempt >= MAX_ATTEMPT) return skip(`attempt ${run.run_attempt} reached the limit of ${MAX_ATTEMPT}`);

  const unpassed = jobs.filter((job) => !PASSING.has(job.conclusion));
  const ranAndFailed = unpassed.find((job) => !neverStarted(job) && !AGGREGATE_JOBS.has(job.name));
  if (ranAndFailed) {
    return skip(`${ranAndFailed.name} ran and ended ${ranAndFailed.conclusion ?? ranAndFailed.status}`);
  }
  if (!unpassed.some(neverStarted)) return skip('no job was left without a runner');

  const targets = unpassed.map((job) => job.name);
  const stale = freshness(run, facts);
  if (stale) return { ...stale, targets };
  return { action: 'rerun', reason: 'every failed job never got a runner or only aggregates such jobs', targets };
}

function recheck({ original, latest, facts }) {
  if (latest.status !== 'completed') return skip(`run status is now ${latest.status}`);
  if (latest.run_attempt !== original.run_attempt) {
    return skip(`run attempt changed from ${original.run_attempt} to ${latest.run_attempt}`);
  }
  return freshness(latest, facts) ?? { action: 'rerun', reason: 'run and head unchanged since the decision', targets: [] };
}

function isExpectedRerunRefusal({ status, message }) {
  return (status === 403 || status === 409) && /already running/i.test(message ?? '');
}

module.exports = { decide, recheck, freshnessLookup, isExpectedRerunRefusal };
