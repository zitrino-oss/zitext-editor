#!/usr/bin/env node
// Checks that CI passed for the exact commit being released.
//
// Usage: verify-release-commit.mjs <commit sha> [<tag or branch>]
// Only runs on main count, and runs on the given tag or branch.
// Reads GITHUB_REPOSITORY, and GITHUB_TOKEN (actions: read) if it is set.
//
// It looks at the runs of ci.yml itself instead of at check runs by name,
// because any workflow in the repository can create a check with any name.
import fs from 'node:fs';
import { fileURLToPath } from 'node:url';

const CI_WORKFLOW = 'ci.yml';

// The checks that the main branch requires. Keep in step with the job names in
// .github/workflows/ci.yml.
export const REQUIRED_JOBS = ['Lint, type-check & build', 'Rust format, check, test & Clippy'];

// Pull request runs test a merge that may not be what ended up on main.
const TRUSTED_EVENTS = new Set(['push', 'schedule', 'workflow_dispatch']);

// CI usually needs 3 to 6 minutes. A run that exists gets time to finish; a run
// that never appears is reported early.
const POLL_SECONDS = 20;
const NO_ANSWER_LIMIT_SECONDS = 3 * 60;
const PENDING_LIMIT_SECONDS = 40 * 60;

/**
 * Decides from the CI runs of one commit, newest first, each with its jobs.
 * The newest run that says anything about the required jobs wins, so a run that
 * was cancelled by a later push doesn't hide the result of an earlier one.
 */
export function evaluateRuns(runs) {
    for (const run of runs) {
        const jobs = REQUIRED_JOBS.map((name) => {
            const job = run.jobs.find((candidate) => candidate.name === name);
            return { name, status: job?.status, conclusion: job?.conclusion };
        });
        const failed = jobs.filter((job) => job.status === 'completed'
            && !['success', 'cancelled', 'skipped'].includes(job.conclusion));
        if (failed.length > 0) {
            const names = failed.map((job) => `"${job.name}" (${job.conclusion})`).join(', ');
            return { state: 'failed', detail: `${names} in ${run.url}` };
        }
        if (jobs.every((job) => job.status === 'completed' && job.conclusion === 'success')) {
            return { state: 'passed', detail: run.url };
        }
        if (run.status !== 'completed') {
            return { state: 'pending', detail: run.url };
        }
    }
    return { state: 'missing' };
}

async function request(path) {
    const { GITHUB_API_URL = 'https://api.github.com', GITHUB_REPOSITORY, GITHUB_TOKEN } = process.env;
    const response = await fetch(`${GITHUB_API_URL}/repos/${GITHUB_REPOSITORY}/${path}`, {
        headers: {
            Accept: 'application/vnd.github+json',
            'X-GitHub-Api-Version': '2022-11-28',
            ...(GITHUB_TOKEN ? { Authorization: `Bearer ${GITHUB_TOKEN}` } : {}),
        },
        signal: AbortSignal.timeout(30_000),
    });
    if (!response.ok) throw new Error(`GitHub API returned ${response.status} for ${path}`);
    return response.json();
}

/**
 * The runs whose result counts, newest first. head_branch is "main" for pushes
 * to main and scheduled runs. For a manual run it is the branch or tag that the
 * run was started on.
 */
export function selectRuns(runs, sha, refName) {
    return runs
        .filter((run) => run.head_sha === sha && TRUSTED_EVENTS.has(run.event)
            && (run.head_branch === 'main' || (Boolean(refName) && run.head_branch === refName)))
        .sort((left, right) => right.run_number - left.run_number);
}

async function loadRuns(sha, refName) {
    const { workflow_runs: runs } = await request(
        `actions/workflows/${CI_WORKFLOW}/runs?head_sha=${sha}&per_page=100`,
    );
    return Promise.all(selectRuns(runs, sha, refName).map(async (run) => {
        const { jobs } = await request(`actions/runs/${run.id}/jobs?filter=latest&per_page=100`);
        return { status: run.status, url: run.html_url, jobs };
    }));
}

async function verifyReleaseCommit(sha, refName) {
    if (!/^[0-9a-f]{40}$/.test(sha)) throw new Error(`Invalid commit: ${sha}`);
    const started = Date.now();
    let lastAnswer = started;
    for (;;) {
        let result;
        try {
            result = evaluateRuns(await loadRuns(sha, refName));
        } catch (error) {
            // One failed request should not end the release, so try again for a while.
            result = { state: 'unavailable', detail: error instanceof Error ? error.message : String(error) };
        }
        if (result.state === 'passed') return result.detail;
        if (result.state === 'failed') {
            throw new Error(`CI failed for ${sha}: ${result.detail}. Release a commit that passes, or re-run CI if the `
                + 'failure was temporary and then re-run the failed jobs of this release.');
        }
        const now = Date.now();
        if (result.state === 'pending') lastAnswer = now;
        if ((now - lastAnswer) / 1000 >= NO_ANSWER_LIMIT_SECONDS) {
            throw new Error(result.state === 'missing'
                ? `CI has no finished result for ${sha}. Merges made by automation don't start CI, and a later push `
                    + 'cancels it. Run the CI workflow on this tag (Actions > CI > Run workflow, or '
                    + `"gh workflow run ${CI_WORKFLOW} --ref <tag>"), then re-run the failed jobs of this release.`
                : `Could not read the CI result for ${sha}: ${result.detail}`);
        }
        if ((now - started) / 1000 >= PENDING_LIMIT_SECONDS) {
            throw new Error(`Gave up waiting for CI on ${sha}: ${result.detail}. `
                + 'Re-run the failed jobs of this release once CI has finished.');
        }
        console.log(`CI is ${result.state}${result.detail ? ` (${result.detail})` : ''}, checking again in ${POLL_SECONDS}s...`);
        await new Promise((resolve) => { setTimeout(resolve, POLL_SECONDS * 1000); });
    }
}

if (process.argv[1] && fileURLToPath(import.meta.url) === fs.realpathSync(process.argv[1])) {
    try {
        const url = await verifyReleaseCommit(process.argv[2] ?? '', process.argv[3]);
        console.log(`CI passed for ${process.argv[2]}: ${url}`);
    } catch (error) {
        console.error(`::error::${error instanceof Error ? error.message : error}`);
        process.exit(1);
    }
}
