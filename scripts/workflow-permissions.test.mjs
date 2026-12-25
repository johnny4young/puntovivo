import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';

const workflowsDir = path.resolve(
  path.dirname(fileURLToPath(import.meta.url)),
  '../.github/workflows'
);
const workflows = readdirSync(workflowsDir)
  .filter(name => /\.ya?ml$/.test(name))
  .map(name => ({
    name,
    source: readFileSync(path.join(workflowsDir, name), 'utf8').replace(/\r\n/g, '\n'),
  }));

/** Splits a workflow into its jobs, keyed by job id. */
function jobsOf(source) {
  const [, body = ''] = source.split(/^jobs:\n/m);
  const parts = body.split(/^ {2}([\w-]+):\n/m).slice(1);
  const jobs = {};
  for (let index = 0; index < parts.length; index += 2) jobs[parts[index]] = parts[index + 1];
  return jobs;
}

test('every workflow declares its token permissions', () => {
  assert.ok(workflows.length > 0, 'no workflows found');
  for (const { name, source } of workflows) {
    assert.match(source, /^permissions:/m, `${name} would inherit the repository default token`);
  }
});

test('no job hands every repository secret to a workflow from another repository', () => {
  let externalCalls = 0;
  for (const { name, source } of workflows) {
    for (const [id, job] of Object.entries(jobsOf(source))) {
      if (!/^ {4}uses: (?!\.\/)/m.test(job)) continue;
      externalCalls += 1;
      assert.doesNotMatch(job, /^ {4}secrets: inherit/m, `${name}: ${id}`);
    }
  }
  assert.ok(externalCalls > 0, 'expected at least one external reusable workflow');
});

test('only the feed job of a release can deploy Pages or mint an OIDC token', () => {
  const { source } = workflows.find(({ name }) => name === 'release.yml');
  assert.match(source, /^permissions:\n {2}contents: read\n\n/m);

  const elevated = Object.entries(jobsOf(source))
    .filter(([, job]) => /^ {6}(?:pages|id-token): write$/m.test(job))
    .map(([id]) => id);
  assert.deepEqual(elevated, ['publish-feed']);
});
