// Waits for this run's browser bundle, for the packaging jobs of
// .github/workflows/release.yml. They no longer wait for the web job to end
// before they start: they build beside it and wait here, just before the
// step that fetches the bundle. Done once the web job's Upload step has
// passed; fails at once if the job ended without that, and after 45 minutes
// otherwise.
//
// A poll the API answers with a server error (5xx) or a rate limit (429), or
// does not answer at all, is only logged, and the next poll tries again: the
// API stumbles now and then, and one such answer used to fail the whole job.
// Any other error from the API still ends the wait at once.
//
// One API request every 20 s per waiting job: thirteen jobs waiting at once
// stay far inside what the run's token may ask for.
const WEB_JOB = 'web bundle';
const UPLOAD_STEP = 'Upload';
const EVERY_MS = 20 * 1000;
const AT_MOST_MS = 45 * 60 * 1000;

// Whether a failed poll is only a stumble worth another try. Octokit reports
// a request that got no answer as a 500, but such an error may also come with
// no status at all.
const passing = (error) => !error?.status || error.status >= 500 || error.status === 429;

module.exports = async ({ github, context, core }) => {
  const deadline = Date.now() + AT_MOST_MS;
  for (;;) {
    // After a failed poll there are no jobs to look at, so only the deadline
    // below applies.
    let jobs = [];
    try {
      const { data } = await github.rest.actions.listJobsForWorkflowRun({
        owner: context.repo.owner,
        repo: context.repo.repo,
        run_id: context.runId,
        filter: 'latest',
        per_page: 100,
      });
      jobs = data.jobs;
    } catch (error) {
      if (!passing(error)) throw error;
      const what = error?.status ? `HTTP ${error.status}` : 'no answer';
      core.warning(`Could not read the run's jobs (${what}: ${error?.message}); trying again.`);
    }
    const web = jobs.find((job) => job.name === WEB_JOB);
    const upload = web && (web.steps || []).find((step) => step.name === UPLOAD_STEP);
    if (upload && upload.status === 'completed' && upload.conclusion === 'success') {
      core.info('The browser bundle is uploaded.');
      return;
    }
    if (web && web.status === 'completed') {
      core.setFailed(`The ${WEB_JOB} job ended (${web.conclusion}) without uploading the bundle.`);
      return;
    }
    if (Date.now() > deadline) {
      core.setFailed(`No browser bundle after ${AT_MOST_MS / 60000} minutes.`);
      return;
    }
    await new Promise((resolve) => setTimeout(resolve, EVERY_MS));
  }
};
