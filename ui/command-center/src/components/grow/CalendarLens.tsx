/**
 * The Calendar lens — the content calendar section, its day groups, and the
 * per-post row that edits, schedules, approves and regenerates one post.
 *
 * Split out of GrowView.tsx (R9). The section wrapper moved down with the rows
 * it renders so the whole calendar is one file; GrowView owns the post STATE
 * (it is shared with the analytics funnel) and hands it in.
 */

import { slabAttrs } from '../common/Slab';
import { cardAttrs } from '../common/Card';
import { useEffect, useState } from 'react';
import type { CSSProperties } from 'react';
import { font, radius, space, textSize } from '../../styles/tokens';
import type { ThemeColors } from '../../styles/tokens';
import { apiFetch } from '../../lib/api';
import { AsOf } from '../common/AsOf';
import { Button } from '../common/Button';
import { Select, TextArea, TextField } from '../common/Field';
import type { Project } from '../projects/types';
import {
  fromDatetimeLocalValue,
  groupPostsByDay,
  filterByQueue,
  queueBucket,
  queueCounts,
  readMediaMeta,
  readPostMeta,
  toDatetimeLocalValue,
  QUEUE_FILTERS,
  type PostStatus,
  type QueueFilter,
  type SocialCard,
  stillProvenance,
} from './calendarPosts';
import { draftPostPrompt } from './growStrategy';
import { growChip } from './growStyles';
import { Chip, type ChipTone } from '../common/Chip';
import { growCard, growLabel } from './growChrome';
import { ROW_INNER_R, ROW_PAD, ROW_R, CARD_R } from './growGeometry';
import { SEGMENT_STRIP_PAD, SEGMENT_STRIP_RADIUS, segmentedTab } from './growStyles';

/** R6: one chip style per meaning. A post's schedule state — Draft / Scheduled
 *  / Posted / Needs attention — is the semantic status and gets the tone; the
 *  same buckets `queueBucket()` uses for the Calendar's filter tabs, so a row
 *  can never disagree with its own filter. Format and channel ("carousel",
 *  "ig") are neutral tags, not statuses, and stay a plain outline whatever
 *  they say. This replaces four look-alike chips (POSTED / READY / IG /
 *  CAROUSEL, QA 2026-09-25) that read as one undifferentiated row of pills. */
const STATUS_CHIP_LABEL: Record<ReturnType<typeof queueBucket>, string> = {
  draft: 'Draft', scheduled: 'Scheduled', posted: 'Posted', attention: 'Needs attention',
};
const STATUS_CHIP_TONE: Record<ReturnType<typeof queueBucket>, ChipTone> = {
  draft: 'neutral', scheduled: 'accent', posted: 'success', attention: 'danger',
};
import { ErrorState, LoadingState } from './GrowStateBlocks';
import { HiggsfieldConnect, NETWORKS, PostizConnect, ProjectChannels, useProjectPublisher, type ProjectPublisherConnection } from './PublisherSettings';
import { PostStill, PostVideo } from './PostMedia';
import type { LoadState } from './growTypes';

/** The still's column: wide enough for its provenance line and the button
 *  under the 72px thumbnail without the text column jumping around. */
const STILL_COLUMN_W = 112;

function deliveryLabel(state: string | null): string {
  switch (state?.toLowerCase()) {
    case 'published': return 'Published';
    case 'queue': return 'Queued for delivery';
    case 'draft': return 'Saved as a draft in Postiz';
    case 'error': return 'Delivery failed';
    case 'not_found': return 'Receipt missing from the scheduled date range';
    default: return state ? `Postiz reports ${state}` : 'Accepted by Postiz. Delivery status is pending.';
  }
}

/**
 * The lens section: the header and its hand-off, the three connection rows, and
 * whichever of loading / error / empty / calendar the post state calls for.
 */
export function CalendarSection({
  active, colors, agentName, send, posts, postsState, postsMutationError, onReload, onMutate,
}: {
  active: Project;
  colors: ThemeColors;
  agentName: string;
  send: (prompt: string) => void;
  posts: SocialCard[];
  postsState: LoadState;
  postsMutationError: string | null;
  onReload: (opts?: { silent?: boolean }) => void;
  onMutate: (projectId: string, post: SocialCard, body: Record<string, unknown> | null) => Promise<void>;
}) {
  // UX_BENCHMARK_RESEARCH §9 (dagK 2026-09-25: Buffer's queue): one list,
  // filtered by status, instead of every post's state only ever readable by
  // scanning its own chip. Reset to "All" on a project switch — a filter
  // chosen on one project silently applied to the next would hide posts with
  // no sign anything was filtered.
  const [queueFilter, setQueueFilter] = useState<QueueFilter>('all');
  useEffect(() => { setQueueFilter('all'); }, [active.id]);
  const counts = queueCounts(posts);
  const filtered = filterByQueue(posts, queueFilter);

  return (
    <section>
      <div style={{ display: 'flex', alignItems: 'center', gap: space.lg, margin: `0 0 ${space.xl}px` }}>
        <h3 style={{ ...growLabel(colors), margin: 0 }}>Content calendar</h3>
        <span style={{ fontSize: textSize.micro, color: colors.textDim, background: colors.fillSubtle, padding: `1px ${space.sm}px`, borderRadius: radius.pill, fontVariantNumeric: 'tabular-nums' }}>{posts.length}</span>
        <div style={{ flex: 1 }} />
        <Button
          colors={colors}
          onClick={() => send(draftPostPrompt(active.name))}
          size="regular"
          style={{ fontFamily: font.body }}
        >+ Draft a post with {agentName}</Button>
      </div>
      <details style={{ marginBottom: space.xl }}>
        <summary style={{ cursor: 'pointer', padding: space.md }}>Publishing accounts and media connections</summary>
        <HiggsfieldConnect colors={colors} />
        <PostizConnect colors={colors} />
        <ProjectChannels projectId={active.id} colors={colors} />
      </details>
      {postsMutationError && (
        <div role="alert" style={{
          fontSize: textSize.caption, color: colors.danger, marginBottom: space.lg,
          background: colors.bgDeeper, border: `1px solid ${colors.border}`,
          borderRadius: ROW_R, padding: `${space.md}px ${space.lg}px`,
        }}>
          Couldn&apos;t save changes: {postsMutationError}
        </div>
      )}
      {postsState === 'error' ? (
        <ErrorState
          colors={colors}
          inline
          message="Couldn't load the content calendar."
          onRetry={() => onReload()}
        />
      ) : postsState === 'loading' ? (
        <LoadingState colors={colors} inline label="Loading posts…" />
      ) : posts.length === 0 ? (
        <div {...slabAttrs} style={{
          border: `1px solid ${colors.border}`, borderRadius: CARD_R, padding: space.huge,
          fontSize: textSize.caption, color: colors.textDim,
        }}>
          No posts yet. Draft one with {agentName} above — it is written in this project's voice, a still is generated, and Approve schedules it on this project's connected accounts when you are ready.
        </div>
      ) : (
        <>
          <div
            role="tablist"
            aria-label="Filter posts by status"
            data-testid="queue-filter"
            style={{
              display: 'flex', gap: SEGMENT_STRIP_PAD, flexWrap: 'wrap',
              background: colors.bgDeeper, borderRadius: SEGMENT_STRIP_RADIUS, padding: SEGMENT_STRIP_PAD,
              marginBottom: space.lg,
            }}
          >
            {QUEUE_FILTERS.map(({ id, label }) => {
              const selected = queueFilter === id;
              const n = id === 'all' ? posts.length : counts[id];
              // "Needs attention" only earns a tab when something is actually
              // in it — an always-present empty bucket for a state most
              // projects never hit is noise, not a queue.
              if (id === 'attention' && n === 0) return null;
              return (
                <button
                  key={id}
                  className="pa-btn"
                  role="tab"
                  aria-selected={selected}
                  tabIndex={0}
                  onClick={() => setQueueFilter(id)}
                  style={segmentedTab(colors, selected)}
                >
                  {label} ({n})
                </button>
              );
            })}
          </div>
          {filtered.length === 0 ? (
            <div {...slabAttrs} style={{
              border: `1px solid ${colors.border}`, borderRadius: CARD_R, padding: space.huge,
              fontSize: textSize.caption, color: colors.textDim,
            }}>
              No posts in {QUEUE_FILTERS.find((f) => f.id === queueFilter)?.label.toLowerCase()}.
            </div>
          ) : (
            <CalendarLens
              projectId={active.id}
              posts={filtered}
              colors={colors}
              onMutate={onMutate}
              onReload={() => onReload({ silent: true })}
            />
          )}
        </>
      )}
    </section>
  );
}

function CalendarLens({
  projectId, posts, colors, onMutate, onReload,
}: {
  projectId: string;
  posts: SocialCard[];
  colors: ThemeColors;
  onMutate: (projectId: string, post: SocialCard, body: Record<string, unknown> | null) => Promise<void>;
  onReload: () => void;
}) {
  const groups = groupPostsByDay(posts);
  const connected = useProjectPublisher(projectId, posts);
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: space.xxl }}>
      {groups.map((group) => (
        <div key={group.day}>
          <div style={{ ...growLabel(colors), marginBottom: space.md }}>{group.label}</div>
          <div style={{ display: 'flex', flexDirection: 'column', gap: space.md }}>
            {group.posts.map((post) => (
              <CalendarPostRow
                key={post.id}
                projectId={projectId}
                post={post}
                colors={colors}
                onMutate={onMutate}
                onReload={onReload}
                connected={connected}
              />
            ))}
          </div>
        </div>
      ))}
    </div>
  );
}

function CalendarPostRow({
  projectId, post, colors, onMutate, onReload, connected,
}: {
  projectId: string;
  post: SocialCard;
  /** Channel ids this project can publish to; null while unknown. */
  connected: ProjectPublisherConnection | null;
  colors: ThemeColors;
  onMutate: (projectId: string, post: SocialCard, body: Record<string, unknown> | null) => Promise<void>;
  onReload: () => void;
}) {
  const meta = readPostMeta(post);
  const media = readMediaMeta(post);
  const [editing, setEditing] = useState(false);
  const [title, setTitle] = useState(post.title);
  const [body, setBody] = useState(post.description ?? '');
  const [when, setWhen] = useState(toDatetimeLocalValue(meta.scheduledFor));
  const [status, setStatus] = useState<PostStatus>(meta.status);
  const [busy, setBusy] = useState(false);
  const [feedback, setFeedback] = useState(media.mediaFeedback);
  const [receiptId, setReceiptId] = useState('');
  const [actionError, setActionError] = useState<string | null>(null);

  useEffect(() => {
    if (editing) return;
    setTitle(post.title);
    setBody(post.description ?? '');
    setWhen(toDatetimeLocalValue(meta.scheduledFor));
    setStatus(meta.status);
    setFeedback(media.mediaFeedback);
  }, [post.title, post.description, meta.scheduledFor, meta.status, media.mediaFeedback, editing]);

  // `.pa-btn` owns the cursor now: `wait` while busy was the only feedback this
  // row had, and it said nothing about hover, press or disabled.
  const btn: CSSProperties = growChip();
  const statusBucket = queueBucket(post);
  const channelLabel = media.channel
    ? (NETWORKS.find((n) => n.id === media.channel)?.label ?? media.channel)
    : null;

  const saveEdit = async () => {
    setBusy(true);
    try {
      await onMutate(projectId, post, { title, description: body });
      setEditing(false);
      return true;
    } catch { /* surfaced by parent */ return false; }
    finally { setBusy(false); }
  };

  const saveSchedule = async (nextWhen: string, nextStatus: PostStatus) => {
    setBusy(true);
    setWhen(nextWhen);
    setStatus(nextStatus);
    const scheduledFor = fromDatetimeLocalValue(nextWhen);
    const metadataJson = {
      ...(post.metadataJson ?? {}),
      postStatus: nextStatus,
      ...(scheduledFor ? { scheduledFor } : {}),
    };
    if (!scheduledFor) delete (metadataJson as Record<string, unknown>).scheduledFor;
    try {
      await onMutate(projectId, post, { metadataJson });
    } catch { /* surfaced by parent */ }
    finally { setBusy(false); }
  };

  const approve = async () => {
    setBusy(true);
    setActionError(null);
    try {
      const updated = await apiFetch<{ metadataJson?: Record<string, unknown> }>(`/api/projects/${encodeURIComponent(projectId)}/cards/${encodeURIComponent(post.id)}/approve`, {
        method: 'POST',
      });
      onReload();
      if (updated?.metadataJson?.postStatus === 'publish_failed') {
        setActionError(String(updated.metadataJson.lastPublishError || 'Publishing failed. Retry the post after checking its account connection.'));
      }
    } catch (error) {
      setActionError(`Couldn't approve this post: ${error instanceof Error ? error.message : String(error)}`);
    } finally { setBusy(false); }
  };

  /** Re-attempt a publish that previously failed (`postStatus === 'publish_failed'`).
   *  Same submission path Approve uses; the outcome — scheduled again, or
   *  failed again with a fresh error — comes back on the reloaded card, so
   *  there is nothing to reconcile locally beyond refetching. */
  const retryPublish = async () => {
    setBusy(true);
    setActionError(null);
    try {
      const updated = await apiFetch<{ metadataJson?: Record<string, unknown> }>(`/api/projects/${encodeURIComponent(projectId)}/cards/${encodeURIComponent(post.id)}/publish/retry`, {
        method: 'POST',
      });
      onReload();
      if (updated?.metadataJson?.postStatus === 'publish_failed') {
        setActionError(String(updated.metadataJson.lastPublishError || 'Publishing failed again. Check the account connection and retry.'));
      }
      return true;
    } catch (error) {
      setActionError(`Couldn't retry publishing: ${error instanceof Error ? error.message : String(error)}`);
      return false;
    } finally { setBusy(false); }
  };

  const retryMedia = async () => {
    setBusy(true);
    setActionError(null);
    try {
      await apiFetch(`/api/projects/${encodeURIComponent(projectId)}/cards/${encodeURIComponent(post.id)}/media/retry`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ feedback: feedback.trim() || undefined }),
      });
      onReload();
      return true;
    } catch (error) {
      setActionError(`Couldn't regenerate the still: ${error instanceof Error ? error.message : String(error)}`);
      return false;
    }
    finally { setBusy(false); }
  };

  const refreshReceipt = async (postId?: string) => {
    setBusy(true);
    setActionError(null);
    try {
      const updated = await apiFetch<{ metadataJson?: Record<string, unknown> }>(
        `/api/projects/${encodeURIComponent(projectId)}/cards/${encodeURIComponent(post.id)}/publish/refresh${postId ? `?postId=${encodeURIComponent(postId)}` : ''}`,
        { method: 'POST' },
      );
      onReload();
      const receiptError = updated?.metadataJson?.publisherRefreshError;
      if (typeof receiptError === 'string' && receiptError.trim()) setActionError(receiptError);
    } catch (error) {
      setActionError(`Couldn't refresh the Postiz receipt: ${error instanceof Error ? error.message : String(error)}`);
    } finally { setBusy(false); }
  };

  const remove = async () => {
    setBusy(true);
    try { await onMutate(projectId, post, null); return true; }
    catch { /* surfaced by parent */ return false; }
    finally { setBusy(false); }
  };

  const canApprove = status === 'draft' && media.mediaStatus === 'ready';
  const calendarOnly = connected?.configured === false;
  const unconnectedNetwork = connected?.configured && (!media.channel || !connected.channels.has(media.channel))
    ? channelLabel ?? 'a posting account'
    : null;
  const canRetryStill = status === 'draft' && media.mediaStatus !== 'generating';
  const submitted = Boolean(meta.publisherPostId) || status === 'publish_unconfirmed';

  return (
    <div {...cardAttrs} style={growCard(colors, { r: ROW_R, pad: ROW_PAD })}>
      <div style={{ display: 'flex', alignItems: 'center', flexWrap: 'wrap', gap: space.md, marginBottom: space.sm }}>
        <Chip kind="static" tone={STATUS_CHIP_TONE[statusBucket]}>
          {STATUS_CHIP_LABEL[statusBucket]}
        </Chip>
        {/* A still in flight is worth a quiet word; "ready" is the expected
            resting state and says nothing a silent thumbnail doesn't already
            say, so it earns no chip. A failed still is already covered by
            "Needs attention" above — this never doubles that claim. */}
        {media.mediaStatus === 'generating' && (
          <Chip kind="static" tone="warning">Generating still…</Chip>
        )}
        {channelLabel && <Chip kind="static" tone="neutral">{channelLabel}</Chip>}
        {media.format && <Chip kind="static" tone="neutral">{media.format}</Chip>}
        <div style={{ flex: 1 }} />
        {!editing ? (
          <>
            {!submitted && <Button colors={colors} type="button" size="regular" style={btn} disabled={busy} onClick={() => setEditing(true)}>Edit</Button>}
            <Button colors={colors} type="button" size="regular" style={btn} disabled={busy} onClick={() => remove()}>
              {submitted ? 'Remove calendar copy' : 'Delete'}
            </Button>
          </>
        ) : (
          <>
            <Button colors={colors} type="button" size="regular" style={btn} disabled={busy} onClick={() => saveEdit()}>Save</Button>
            <Button colors={colors} type="button" size="regular" style={btn} disabled={busy} onClick={() => setEditing(false)}>Cancel</Button>
          </>
        )}
      </div>
      <div style={{ display: 'flex', gap: space.xl, alignItems: 'flex-start' }}>
        {/* The Reel wins the slot when there is one: it is the artefact being
            approved, and the still is only its first frame — showing the poster
            beside the video would be the same picture twice. A post with no
            video keeps the thumbnail it always had. */}
        {media.videoFile ? (
          <PostVideo
            projectId={projectId}
            cardId={post.id}
            filename={media.videoFile}
            posterFilename={media.stillFile}
            cacheKey={media.mediaStatus}
            colors={colors}
          />
        ) : media.stillFile ? (
          // The still and the control that replaces it, together.
          // "Regenerate still" used to live only at the far right of the
          // card's last row, a screen-width away from the image it acts on.
          // Provenance ("AI still · made 8 days ago") moved OUT of this
          // column (QA 2026-09-25): at the 112px thumbnail width it wrapped
          // to three lines and pushed the button down unpredictably. It now
          // sits in the meta row under the title, which has the row's full
          // width to say it in one line.
          <div
            data-testid="post-still-column"
            style={{ display: 'flex', flexDirection: 'column', alignItems: 'flex-start', gap: space.xs, flexShrink: 0, width: STILL_COLUMN_W }}
          >
            <PostStill
              projectId={projectId}
              cardId={post.id}
              filename={media.stillFile}
              cacheKey={media.mediaStatus}
              colors={colors}
              alt={post.title}
            />
            {canRetryStill && (
              <Button
                colors={colors}
                type="button"
                size="small"
                style={btn}
                disabled={busy}
                pending={busy}
                onClick={() => retryMedia()}
              >Regenerate still</Button>
            )}
          </div>
        ) : null}
        <div style={{ flex: 1, minWidth: 0 }}>
      {editing ? (
        <>
          {/* C6: the Field primitive (rim, hover rim, the ring hard on the
              edge); corners concentric with the row. */}
          <TextField
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            aria-label="Post title"
            style={{
              width: '100%', fontWeight: 600,
              borderRadius: ROW_INNER_R, marginBottom: space.sm,
            }}
          />
          <TextArea
            value={body}
            onChange={(e) => setBody(e.target.value)}
            aria-label="Post body"
            rows={3}
            style={{
              width: '100%', lineHeight: 1.5,
              color: colors.textMuted, borderRadius: ROW_INNER_R,
            }}
          />
        </>
      ) : (
        <>
          <div style={{ fontSize: textSize.body, fontWeight: 600, overflowWrap: 'anywhere', color: colors.text }}>{post.title}</div>
          {/* Moved from the 112px thumbnail column, where it wrapped to three
              lines (QA 2026-09-25) — the meta row has the row's full width. */}
          {!media.videoFile && media.stillFile && (
            <div data-testid="still-provenance" style={{ fontSize: textSize.micro, color: colors.textDim, marginTop: space.xs / 2 }}>
              {stillProvenance(media)}
            </div>
          )}
          {post.description && (
            <div style={{ fontSize: textSize.caption, color: colors.textMuted, marginTop: space.xs, lineHeight: 1.5, whiteSpace: 'pre-wrap', overflowWrap: 'anywhere' }}>{post.description}</div>
          )}
        </>
      )}
        </div>
      </div>
      {media.mediaError && (
        <div style={{ fontSize: textSize.micro, color: colors.textDim, marginTop: space.md }}>{media.mediaError}</div>
      )}
      {status === 'publish_unconfirmed' && (
        <div role="status" data-testid="publish-unconfirmed" style={{ marginTop: space.md, fontSize: textSize.small, color: colors.textMuted }}>
          <strong>Check this post in Postiz.</strong> Look for its title under scheduled and published posts for this account. Delivery is unconfirmed and repeat submission is paused.
          {meta.lastPublishAttemptAt && <> <AsOf asOf={meta.lastPublishAttemptAt} prefix="Last tried" /></>}
          {post.metadataJson?.publisherSubmission != null && (
            <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.md, marginTop: space.md }}>
              <TextField aria-label="Postiz post ID" placeholder="Postiz post ID" value={receiptId} onChange={e => setReceiptId(e.target.value)} />
              <Button colors={colors} type="button" size="regular" style={btn} disabled={busy || !receiptId.trim()}
                onClick={() => refreshReceipt(receiptId.trim())}>Link existing receipt</Button>
            </div>
          )}
        </div>
      )}
      {status === 'publish_failed' && (
        <div
          role="alert"
          data-testid="publish-error"
          style={{
            display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.md,
            fontSize: textSize.micro, color: colors.danger, marginTop: space.md,
            background: colors.bgDeeper, border: `1px solid ${colors.border}`,
            borderRadius: ROW_INNER_R, padding: `${space.sm}px ${space.md}px`,
          }}
        >
          <span style={{ flex: 1, minWidth: 0 }}>
            {meta.lastPublishError ?? 'Publishing failed.'}
            {meta.lastPublishAttemptAt && (
              <>
                {' · '}
                <AsOf asOf={meta.lastPublishAttemptAt} prefix="Last tried" />
              </>
            )}
          </span>
          <Button
            colors={colors}
            type="button"
            size="regular"
            style={btn}
            disabled={busy}
            onClick={() => retryPublish()}
          >Retry publish</Button>
        </div>
      )}
      {meta.publisherPostId ? (
        <div
          data-testid="publisher-receipt"
          style={{ marginTop: space.md, paddingTop: space.md, borderTop: `1px solid ${colors.border}`, color: colors.textMuted, fontSize: textSize.caption }}
        >
          <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: space.md }}>
            <strong style={{ color: colors.text }}>{deliveryLabel(meta.publisherState)}</strong>
            {meta.publisherReleaseUrl && (
              <a href={meta.publisherReleaseUrl} target="_blank" rel="noopener noreferrer" style={{ color: colors.cyan }}>Open published post</a>
            )}
            <Button colors={colors} type="button" size="small" style={btn} disabled={busy} onClick={() => refreshReceipt()}>
              Refresh status
            </Button>
          </div>
          <details style={{ marginTop: space.sm, fontSize: textSize.caption }}>
            <summary style={{ cursor: 'pointer' }}>Delivery receipt</summary>
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: space.md, marginTop: space.xs }}>
              <code style={{ overflowWrap: 'anywhere' }}>{meta.publisherPostId}</code>
              {meta.publisherPublishDate && <AsOf asOf={meta.publisherPublishDate} prefix="Provider time" />}
              {meta.publisherLastCheckedAt && <AsOf asOf={meta.publisherLastCheckedAt} prefix="Checked" />}
            </div>
          </details>
          {meta.publisherError && (
            <div role="status" style={{ marginTop: space.xs, color: colors.warning }}>
              Postiz reports: {meta.publisherError}. Review the post in Postiz before submitting anything again.
            </div>
          )}
          {meta.publisherRefreshError && <div role="alert" style={{ marginTop: space.xs, color: colors.warning }}>{meta.publisherRefreshError}</div>}
        </div>
      ) : status === 'scheduled' ? (
        <div data-testid="calendar-only-receipt" role="note" style={{ marginTop: space.md, color: colors.textDim, fontSize: textSize.micro }}>
          Calendar only · no Postiz receipt was saved for this post. It has not been confirmed as published.
        </div>
      ) : null}
      {actionError && (
        <div
          role="alert"
          data-testid="post-action-error"
          style={{ fontSize: textSize.micro, color: colors.danger, marginTop: space.md }}
        >{actionError}</div>
      )}
      <div style={{ display: 'flex', flexWrap: 'wrap', gap: space.md, marginTop: space.lg, alignItems: 'center' }}>
        {!submitted && <label style={{ fontSize: textSize.micro, color: colors.textDim, display: 'flex', alignItems: 'center', gap: space.sm }}>
          Schedule
          {/* C6: the 11px text these compact controls had. R3: the medium
              box (24, as Approve on this row — they were 22px small fields). */}
          <TextField
            size="regular"
            type="datetime-local"
            aria-label="Reschedule post"
            value={when}
            disabled={busy || status === 'publish_unconfirmed' || status === 'publish_failed' || Boolean(meta.publisherPostId)}
            onChange={(e) => setWhen(e.target.value)}
            onBlur={() => {
              if (when === toDatetimeLocalValue(meta.scheduledFor)) return;
              void saveSchedule(when, status);
            }}
            style={{ borderRadius: ROW_INNER_R, fontSize: textSize.micro }}
          />
        </label>}
        {(status === 'scheduled' || status === 'posted') && !meta.publisherPostId && (
        <label style={{ fontSize: textSize.micro, color: colors.textDim, display: 'flex', alignItems: 'center', gap: space.sm }}>
          Calendar status
          <Select
            size="regular"
            aria-label="Post status"
            value={status}
            disabled={busy}
            onChange={(e) => void saveSchedule(when, e.target.value as PostStatus)}
            style={{ borderRadius: ROW_INNER_R, fontSize: textSize.micro }}
          >
            <option value="scheduled">scheduled</option>
            <option value="posted">posted</option>
          </Select>
        </label>
        )}
        {canApprove && (
          <Button
            colors={colors}
            type="button"
            disabled={busy || Boolean(unconnectedNetwork)}
            onClick={() => approve()}
            size="regular"
            style={{
              ...btn,
              '--pa-btn-fg': colors.accentText,
              '--pa-btn-border': colors.borderHi,
              '--pa-btn-border-hover': colors.cyan,
              '--pa-btn-weight': 600,
            } as CSSProperties}
          >{calendarOnly ? 'Schedule on calendar' : 'Approve'}</Button>
        )}
      </div>
      {canApprove && calendarOnly && (
        <div role="note" style={{ fontSize: textSize.micro, color: colors.textMuted, marginTop: space.sm }}>
          Postiz is disconnected. Scheduling here saves the date on your calendar.
        </div>
      )}
      {canApprove && unconnectedNetwork && (
        <div role="note" style={{ fontSize: textSize.micro, color: colors.warning, marginTop: space.sm }}>
          Connect {unconnectedNetwork} under Publishing accounts and media connections to approve this post.
        </div>
      )}
      {canRetryStill && (
        <div style={{ display: 'flex', gap: space.md, marginTop: space.lg, alignItems: 'flex-start' }}>
          {/* With a still on screen the button sits beside it and these notes
              feed it; a post with no still yet keeps the button here. */}
          <TextArea
            size="small"
            value={feedback}
            onChange={(e) => setFeedback(e.target.value)}
            disabled={busy}
            aria-label="Still taste notes"
            placeholder="Notes for the next still (used by Regenerate still) — copy stays"
            rows={2}
            style={{ flex: 1, borderRadius: ROW_INNER_R }}
          />
          {!media.stillFile || media.videoFile ? (
            <Button
              colors={colors}
              type="button"
              size="regular"
              style={btn}
              disabled={busy}
              onClick={() => retryMedia()}
            >Regenerate still</Button>
          ) : null}
        </div>
      )}
    </div>
  );
}
