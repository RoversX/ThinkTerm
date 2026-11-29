// Waits for this run's browser bundle, for the packaging jobs of
// .github/workflows/release.yml. They no longer wait for the web job to end
// before they start: they build beside it and wait here, just before the
// step that fetches the bundle. Done once the web job's Upload step has
// passed; fails at once if the job ended without that, and after 45 minutes
// otherwise.
//
// One API request every 20 s per waiting job: thirteen jobs waiting at once
// stay far inside what the run's token may ask for.
const WEB_JOB = 'web bundle';
const UPLOAD_STEP = 'Upload';
const EVERY_MS = 20 * 1000;
const AT_MOST_MS = 45 * 60 * 1000;

module.exports = async ({ github, context, core }) => {
  const deadline = Date.now() + AT_MOST_MS;
  for (;;) {
    const { data } = await github.rest.actions.listJobsForWorkflowRun({
      owner: context.repo.owner,
      repo: context.repo.repo,
      run_id: context.runId,
      filter: 'latest',
      per_page: 100,
    });
    const web = data.jobs.find((job) => job.name === WEB_JOB);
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
