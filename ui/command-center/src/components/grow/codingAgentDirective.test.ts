/** @vitest-environment jsdom */
import { describe, expect, it } from 'vitest';
import { rememberedAgent } from './ActionCard';
import { CODING_AGENTS } from './codingAgents';
import {
  GROW_ACTION_DONE_PREFIX,
  codingAgentDirective,
} from './codingAgentDirective';

const base = {
  projectName: 'GrocerySaver',
  projectRoot: '/Users/j/dev/grocerysaver',
};

describe('codingAgentDirective', () => {
  it('wraps a drafted SEO post as a coding-agent instruction, not bare copy', () => {
    const text = codingAgentDirective({
      ...base,
      action: {
        evidenceStatus: 'verified',
        actionMode: 'implementation',
        title: 'Publish a comparison post for grocery delivery',
        recommendation: 'Add a post that can rank for the query',
        evidence: '12 of 40 pageviews land on /blog',
        steps: ['Find the content folder', 'Add the post', 'Link it from the index'],
        artifactKind: 'post',
        artifact: 'Grocery delivery is expensive. Here is how to spend less.',
        category: 'seo',
        identity: {
          id: 'act-seo-1',
          targetMetric: 'pageviews',
          targetDir: 'up',
        },
      },
    });

    expect(text).toContain('coding agent');
    expect(text).toContain('GrocerySaver');
    expect(text).toContain('/Users/j/dev/grocerysaver');
    expect(text).toContain('Publish a comparison post');
    expect(text).toContain('Category: seo');
    expect(text).toContain('12 of 40 pageviews');
    expect(text).toContain('Find the content folder');
    expect(text).toContain('copy to publish');
    expect(text).toContain('Grocery delivery is expensive');
    expect(text).toContain('pageviews going up');
    expect(text).toContain(`${GROW_ACTION_DONE_PREFIX} act-seo-1`);
    // A bare post would be this line alone. The wrapper must outrank it.
    expect(text.trim().startsWith('Grocery delivery is expensive')).toBe(false);
  });

  it('keeps a prompt artifact inside a self-contained brief', () => {
    const text = codingAgentDirective({
      ...base,
      action: {
        evidenceStatus: 'verified',
        actionMode: 'implementation',
        title: 'Add FAQPage schema to /deals',
        recommendation: 'Put JSON-LD on the deals route',
        artifactKind: 'prompt',
        artifact: 'Add FAQPage JSON-LD to src/pages/deals.tsx',
        category: 'aeo',
      },
    });
    expect(text).toContain('Add FAQPage JSON-LD to src/pages/deals.tsx');
    expect(text).toContain('Follow the instruction');
    expect(text).not.toContain(`${GROW_ACTION_DONE_PREFIX} `);
  });

  it('still produces a prompt when there is no artifact', () => {
    const text = codingAgentDirective({
      projectName: 'GrocerySaver',
      action: {
        evidenceStatus: 'verified',
        actionMode: 'implementation',
        title: 'Decide whether to kill the deals funnel',
        recommendation: 'This is a human call, but record the decision in the repo if you make it.',
        artifactKind: 'none',
        artifact: null,
      },
    });
    expect(text).toContain('Decide whether to kill the deals funnel');
    expect(text).toContain('There is no separate artifact');
  });
});

describe('codingAgentDirective evidence date', () => {
  // A coding agent was handed August figures as if they were current
  // (the Grocery Savers harness task, 2026-10-28). The directive now dates
  // the evidence and asks for a check.
  it('names the evidence window and when the action was suggested', () => {
    const text = codingAgentDirective({
      projectName: 'GrocerySaver',
      action: {
        evidenceStatus: 'verified', actionMode: 'implementation',
        title: 'Cut the signup form',
        recommendation: 'Two fields.',
        evidence: '88 signup views, 39 completions',
        identity: {
          id: 'act-1',
          createdAt: '2026-11-09T14:01:00Z',
          dataWindow: {
            start: '2026-10-10T14:00:00Z',
            end: '2026-11-09T14:00:00Z',
            dataThrough: '2026-11-08T23:59:00Z',
          },
        },
      },
    });
    expect(text).toContain(
      'Evidence window: 2026-10-10 to 2026-11-08 (UTC), suggested 2026-11-09. '
      + 'Check these figures are still current before acting on them.',
    );
    expect(text.indexOf('88 signup views')).toBeLessThan(text.indexOf('Evidence window'));
  });

  it('dates a legacy action by when it was suggested', () => {
    const text = codingAgentDirective({
      projectName: 'GrocerySaver',
      action: {
        evidenceStatus: 'verified', actionMode: 'implementation',
        title: 'Rewrite the hero',
        recommendation: 'Do it.',
        identity: { id: 'act-2', createdAt: '2026-08-21T11:13:00Z' },
      },
    });
    expect(text).toContain('Evidence date: suggested 2026-08-21; the data window was not recorded.');
  });

  it('adds nothing when it has no date to give', () => {
    const text = codingAgentDirective({
      projectName: 'GrocerySaver',
      action: { title: 'Fix it', recommendation: 'Do it.' },
    });
    expect(text).not.toContain('Evidence');
  });
});

describe('codingAgentDirective project slug', () => {
  const action = { evidenceStatus: 'verified', actionMode: 'implementation', title: 'Fix the funnel', recommendation: 'Do it.' };
  it('names the Permagent project slug so project tools get it, not the path', () => {
    const text = codingAgentDirective({ projectName: 'Acme', projectRoot: '/repo', projectSlug: 'evntally', action });
    expect(text).toContain('Permagent project: evntally');
  });
  it('omits the line when there is no slug', () => {
    const text = codingAgentDirective({ projectName: 'Acme', projectRoot: '/repo', action });
    expect(text).not.toContain('Permagent project:');
  });
});

describe('codingAgentDirective evidence admission', () => {
  it.each([
    ['missing', undefined],
    ['unknown', 'publish_anyway'],
  ])('does not create an implementation directive for a %s mode', (_label, actionMode) => {
    const text = codingAgentDirective({
      ...base,
      action: {
        evidenceStatus: 'verified',
        actionMode,
        title: 'Reduce checkout abandonment',
        recommendation: 'Send download clicks to checkout.',
      },
    });
    expect(text).toContain('no recognized execution mode');
    expect(text).not.toContain('Implement the growth action');
    expect(text).not.toContain('Send download clicks to checkout');
  });

  it('keeps review-only evidence prompts explicitly read-only', () => {
    const text = codingAgentDirective({
      projectName: 'Acme',
      projectRoot: '/repo',
      action: {
        evidenceStatus: 'verified',
        actionMode: 'review_only',
        title: 'Review owner-configured event buy_click for paid_checkout',
        recommendation: 'Confirm the event contract before comparing journey steps.',
        evidence: 'Owner-configured stage click; visitor linkage is unknown.',
        steps: ['Compare the cited call site with the owner-configured stage.'],
      },
    });
    expect(text).toContain('Read-only evidence review');
    expect(text).toContain('Do not create, edit, delete, or deploy files');
    expect(text).not.toContain('Implement the growth action');
    expect(text).not.toContain('## Deliverable');
  });

  it('does not turn a legacy card into an executable prompt', () => {
    const text = codingAgentDirective({
      projectName: 'Acme',
      projectRoot: '/repo',
      action: {
        evidenceStatus: 'unverified',
        title: 'Route /to/candi visitors to checkout',
        recommendation: 'Recover the funnel',
        artifactKind: 'prompt',
        artifact: 'Edit /api/checkout',
      },
    });
    expect(text).toContain('must not be implemented automatically');
    expect(text).not.toContain('Edit /api/checkout');
    expect(text).not.toContain('Implement the growth action');
  });
});

describe('rememberedAgent', () => {
  it('returns the agent last chosen for a project, and the first agent otherwise', () => {
    localStorage.removeItem('grow.sendAgent.p1');
    expect(rememberedAgent('p1')).toBe(CODING_AGENTS[0].id);
    localStorage.setItem('grow.sendAgent.p1', 'permagent');
    expect(rememberedAgent('p1')).toBe('permagent');
    localStorage.setItem('grow.sendAgent.p1', 'not-an-agent');
    expect(rememberedAgent('p1')).toBe(CODING_AGENTS[0].id);
    localStorage.removeItem('grow.sendAgent.p1');
  });
});
