import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';
import { REQUIRED_JOBS, evaluateRuns, selectRuns } from './verify-release-commit.mjs';

const job = (name, conclusion, status = 'completed') => ({ name, status, conclusion });
const run = (conclusions, status = 'completed') => ({
    status,
    url: `https://example.test/${conclusions.join('-')}`,
    jobs: REQUIRED_JOBS.map((name, index) => job(name, conclusions[index])),
});

describe('evaluateRuns', () => {
    it('passes only when every required job succeeded', () => {
        expect(evaluateRuns([run(['success', 'success'])]).state).toBe('passed');
        expect(evaluateRuns([run(['success', 'failure'])]).state).toBe('failed');
        expect(evaluateRuns([run(['success', 'timed_out'])]).state).toBe('failed');
        expect(evaluateRuns([run(['success', 'cancelled'])]).state).toBe('missing');
        expect(evaluateRuns([run(['success', 'skipped'])]).state).toBe('missing');
    });

    it('does not accept a run without the required jobs', () => {
        expect(evaluateRuns([]).state).toBe('missing');
        expect(evaluateRuns([{ status: 'completed', jobs: [job('npm audit', 'success')] }]).state).toBe('missing');
        expect(evaluateRuns([{ status: 'completed', jobs: [job(REQUIRED_JOBS[0], 'success')] }]).state).toBe('missing');
    });

    it('waits for a run that is still going, but reports a failed job right away', () => {
        const [first, second] = REQUIRED_JOBS;
        const running = { status: 'in_progress', jobs: [job(first, 'success'), job(second, null, 'in_progress')] };
        const failing = { status: 'in_progress', jobs: [job(first, 'failure'), job(second, null, 'in_progress')] };
        expect(evaluateRuns([running]).state).toBe('pending');
        expect(evaluateRuns([{ status: 'queued', jobs: [] }]).state).toBe('pending');
        expect(evaluateRuns([failing]).state).toBe('failed');
    });

    it('uses the newest run that has a result', () => {
        const passed = run(['success', 'success']);
        const failed = run(['failure', 'success']);
        const cancelled = run(['cancelled', 'cancelled']);
        expect(evaluateRuns([passed, failed]).state).toBe('passed');
        expect(evaluateRuns([failed, passed]).state).toBe('failed');
        expect(evaluateRuns([cancelled, passed]).state).toBe('passed');
        expect(evaluateRuns([cancelled, failed]).state).toBe('failed');
    });
});

describe('selectRuns', () => {
    const sha = 'a'.repeat(40);
    const ciRun = (run_number, event, head_branch, head_sha = sha) => ({ run_number, event, head_branch, head_sha });
    const numbers = (runs, refName) => selectRuns(runs, sha, refName).map((run) => run.run_number);

    it('accepts runs on main and on the release tag, newest first', () => {
        const runs = [
            ciRun(1, 'push', 'main'),
            ciRun(3, 'workflow_dispatch', 'v1.2.3'),
            ciRun(2, 'schedule', 'main'),
            ciRun(4, 'workflow_dispatch', 'main'),
        ];
        expect(numbers(runs, 'v1.2.3')).toEqual([4, 3, 2, 1]);
    });

    it('ignores runs on another branch or tag, even for the same commit', () => {
        const runs = [ciRun(1, 'workflow_dispatch', 'topic'), ciRun(2, 'workflow_dispatch', 'v1.2.2'), ciRun(3, 'workflow_dispatch', null)];
        expect(numbers(runs, 'v1.2.3')).toEqual([]);
        expect(numbers(runs, '')).toEqual([]);
        expect(numbers(runs, undefined)).toEqual([]);
    });

    it('ignores pull request runs and other commits', () => {
        const runs = [ciRun(1, 'pull_request', 'main'), ciRun(2, 'push', 'main', 'b'.repeat(40))];
        expect(numbers(runs, 'v1.2.3')).toEqual([]);
    });
});

it('looks for jobs that exist in the CI workflow', () => {
    const workflow = readFileSync(new URL('../.github/workflows/ci.yml', import.meta.url), 'utf8');
    for (const name of REQUIRED_JOBS) expect(workflow).toContain(`    name: ${name}\n`);
});
