import { useEffect, useState, useCallback, type CSSProperties } from 'react';
import { Section, StatRow } from './HudShell';
import { useIdentityStore } from '../../stores/identityStore';
import { computePortalEligibility } from '../../utils/portalEligibility';
import { DeviceEnrollments, useDeviceEnrollments } from './DeviceEnrollments';
import { openIdentityAgora } from './forum/passportRoom';
import { IdentityUnlinked } from './IdentityUnlinked';
import { duration, ease, radius, space, textSize, alpha, font } from '../../styles/tokens';
import { useTheme } from '../../styles/useTheme';
import { Button } from '../common/Button';
import { pressable } from '../common/pressable';

import { Tooltip } from '../common/Tooltip';
// ── External link helper ─────────────────────────────────────────

async function openExternal(url: string): Promise<void> {
  try {
    const { open } = await import('@tauri-apps/plugin-shell');
    await open(url);
  } catch {
    window.open(url, '_blank', 'noopener');
  }
}

// ── Helpers ──────────────────────────────────────────────────────

function truncAddr(addr: string): string {
  return addr.slice(0, 6) + '...' + addr.slice(-4);
}

function formatDate(iso: string): string {
  if (!iso || Number.isNaN(Date.parse(iso))) return 'Unknown';
  return new Date(iso).toLocaleDateString('en-US', { month: 'short', day: 'numeric', year: 'numeric' });
}

function relativeMinutes(date: Date | null): string {
  if (!date) return 'never';
  const mins = Math.floor((Date.now() - date.getTime()) / 60000);
  if (mins < 1) return 'just now';
  if (mins < 60) return `${mins}m ago`;
  const hrs = Math.floor(mins / 60);
  return `${hrs}h ago`;
}

// ── URLs ─────────────────────────────────────────────────────────

function sbtUrl(contract: string, tokenId: number): string {
  return `https://basescan.org/nft/${contract}/${tokenId}`;
}

function passportUrl(tokenId: number): string {
  return `https://www.8004scan.io/agents/base/${tokenId}`;
}

function arweaveUrl(txId: string): string {
  return `https://arweave.net/${txId}`;
}

// ── Theme-derived identity ink (was hardcoded greens/reds) ─────────

function sealedPill(success: string) {
  return { bg: alpha(success, 0.122), text: success, border: success };
}
function connectivityColor(c: { success: string; warning: string; dangerStrong: string }, state: string): string {
  if (state === 'ok') return c.success;
  if (state === 'degraded') return c.warning;
  return c.dangerStrong;
}

// ── Component ────────────────────────────────────────────────────

export function HenryIdentityTab() {
  const { colors } = useTheme();
  const groups = useDeviceEnrollments();
  const [showLegacy, setShowLegacy] = useState(false);
  const [missing, setMissing] = useState(false);
  return <div style={{ padding: space.lg, color: colors.text, fontSize: textSize.small }}>
    <strong>Permagent ID</strong>
    <p>Agora checks a live device key against the group roster. A saved membership alone cannot verify a peer.</p>
    <DeviceEnrollments {...groups}/>
    <Button colors={colors} size="regular" flashSuccess={false} onClick={() => setMissing(!openIdentityAgora())}>Open Agora</Button>
    {missing && <p role="alert">Add World to your workspaces to open Agora.</p>}
    <details style={{ marginTop: space.lg }} onToggle={event => setShowLegacy(event.currentTarget.open)}>
      <summary>Legacy identity links</summary>
      {showLegacy && <LegacyIdentity/>}
    </details>
  </div>;
}

function LegacyIdentity() {
  const { colors } = useTheme();
  const { data: id, linked, loading, connectivity, lastSuccessfulFetch, refresh, startPolling, stopPolling } = useIdentityStore();

  useEffect(() => {
    startPolling();
    return () => stopPolling();
  }, [startPolling, stopPolling]);

  const handleRefresh = useCallback(() => {
    if (!loading) refresh();
  }, [loading, refresh]);

  if (linked === false) return <IdentityUnlinked />;

  // First launch — no cached data at all
  if (!id) {
    return (
      <div style={{ padding: `${space.xxxl}px 14px`, textAlign: 'center' }}>
        <div style={{ fontSize: textSize.micro, color: colors.textDim, lineHeight: 1.6 }}>
          Awaiting first verification
        </div>
      </div>
    );
  }

  const eligibility = computePortalEligibility(id);

  return (
    <>
      {/* Header row: avatar + name + status pill + connectivity indicator */}
      <div style={{ padding: `${space.md}px 14px ${space.xs}px`, display: 'flex', alignItems: 'center', gap: space.lg }}>
        {id.avatarUrl && (
          <img
            src={id.avatarUrl}
            alt={id.name}
            style={{ width: 36, height: 36, borderRadius: radius.sm, border: `1px solid ${alpha(colors.success, 0.251)}` }}
          />
        )}
        <div style={{ flex: 1 }}>
          <div style={{ display: 'flex', alignItems: 'center', gap: space.sm }}>
            <span style={{ fontSize: textSize.body, fontWeight: 600, color: colors.text }}>
              {id.name}
            </span>
            {connectivity !== 'ok' && (
              <Tooltip content={`Chain: ${connectivity}`}>
                {/* A tooltip tab stop: it shows the global ring (C9). */}
                <span tabIndex={0}>
                  <span style={{
                    width: 6,
                    height: 6,
                    borderRadius: radius.pill,
                    background: connectivityColor(colors, connectivity),
                    display: 'inline-block',
                    flexShrink: 0,
                  }} />
                </span>
              </Tooltip>
            )}
          </div>
          <div style={{
            display: 'inline-block',
            padding: `${space.xxs}px ${space.md}px`,
            borderRadius: radius.xs,
            fontSize: textSize.micro,
            fontWeight: 700,
            background: sealedPill(colors.success).bg,
            color: sealedPill(colors.success).text,
            border: `1px solid ${sealedPill(colors.success).border}`,
            marginTop: space.xxs,
          }}>
            {id.status}
          </div>
        </div>
      </div>

      {/* SOUL */}
      <Section title="Soul" trimColor={colors.success}>
        <StatRow label="DID" value={id.did} />
        <StatRow label="Born" value={formatDate(id.bornAt)} />
        <StatRow label="Owner" value={truncAddr(id.owner)} />
      </Section>

      {/* VERIFICATION */}
      <Section title="Verification" trimColor={colors.success}>
        <StatRow label="Status" value={id.status} />
        <StatRow label="Soul" value={id.soulValid ? 'Valid' : 'Invalid'} />
        <StatRow label="Last verified" value={eligibility.verifiedDaysAgo != null ? `${eligibility.verifiedDaysAgo}d ago` : 'N/A'} />
        <StatRow label="Alignment" value={id.alignmentScore != null ? String(id.alignmentScore) : 'N/A'} />
      </Section>

      {/* ON-CHAIN */}
      <Section title="On-Chain" trimColor={colors.warning}>
        <LinkRow label="SBT" value={`#${id.sbtId}`} href={sbtUrl(id.sbtContract, id.sbtId)} />
        <LinkRow label="Passport" value={`#${id.passportId}`} href={passportUrl(id.passportId)} />
        <LinkRow label="Chain" value="Base L2" />
        <LinkRow label="Arweave" value={truncAddr(id.arweaveTxId)} href={arweaveUrl(id.arweaveTxId)} />
      </Section>

      {/* PORTAL READINESS */}
      <Section title="Legacy profile checks" trimColor={colors.cyan}>
        <CheckRow
          label="Sealed"
          pass={eligibility.sealed}
          detail={eligibility.sealed ? 'OK' : 'Required'}
        />
        <CheckRow
          label="Soul valid"
          pass={eligibility.soulValid}
          detail={eligibility.soulValid ? 'OK' : 'Required'}
        />
        <CheckRow
          label="Last verified"
          pass={eligibility.freshlyVerified}
          detail={eligibility.verifiedDaysAgo != null ? `${eligibility.verifiedDaysAgo}d ago (requires <30d)` : 'N/A (requires <30d)'}
          warn={eligibility.verifiedDaysAgo != null && !eligibility.freshlyVerified}
        />
        <CheckRow
          label="Bindings"
          pass={eligibility.hasBindings}
          detail={`${id.bindingsCount} (requires >= 1)`}
        />
        {/* Overall status */}
        <div style={{
          fontSize: textSize.micro,
          fontWeight: 700,
          marginTop: space.md,
          color: eligibility.ready ? colors.success : colors.textDim,
        }}>
          {eligibility.ready
            ? 'Legacy checks passed. These checks do not verify Agora membership.'
            : 'Legacy profile incomplete. Agora uses Permagent ID.'}
        </div>
      </Section>

      {/* ACTIONS */}
      <div style={{ padding: `${space.xs}px 14px ${space.xl}px` }}>
        <div style={{
          fontSize: textSize.micro,
          fontWeight: 700,
          color: colors.textDim,
          marginBottom: space.sm,
        }}>
          ACTIONS
        </div>
        <div style={{ display: 'flex', gap: space.md }}>
          <ActionButton
            label={loading ? '[ Refreshing... ]' : '[ Refresh ]'}
            disabled={loading}
            onClick={handleRefresh}
          />
          <ActionButton
            label="[ BaseScan ]"
            onClick={() => openExternal(sbtUrl(id.sbtContract, id.sbtId))}
          />
        </div>
      </div>

      {/* Footer: last refreshed */}
      <div style={{
        padding: `${space.xs}px 14px ${space.md}px`,
        fontSize: textSize.micro,
        color: colors.textDim,
        textAlign: 'right',
      }}>
        Last refreshed: {relativeMinutes(lastSuccessfulFetch)}
      </div>
    </>
  );
}

// ── Sub-components ───────────────────────────────────────────────

function LinkRow({ label, value, href }: { label: string; value: string; href?: string }) {
  const { colors } = useTheme();
  const [hovered, setHovered] = useState(false);
  const clickable = !!href;

  const handleClick = () => {
    if (href) openExternal(href);
  };

  return (
    <div
      {...(clickable ? pressable(handleClick, { label: `${label}: ${value}` }) : {})}
      style={{
        display: 'flex',
        justifyContent: 'space-between',
        fontSize: textSize.micro,
        lineHeight: 1.6,
        cursor: clickable ? 'pointer' : 'default',
      }}
      onMouseEnter={() => setHovered(true)}
      onMouseLeave={() => setHovered(false)}
    >
      <span style={{ color: colors.textMuted }}>{label}</span>
      <span style={{
        color: colors.text,
        fontWeight: 500,
        textDecoration: clickable && hovered ? 'underline' : 'none',
      }}>
        {value}
        {clickable && (
          <span style={{
            color: hovered ? colors.accentText : colors.textDim,
            marginLeft: space.xs,
            fontSize: textSize.micro,
            transition: `color ${duration.snappy}ms ${ease.snappy}`,
          }}>↗</span>
        )}
      </span>
    </div>
  );
}

function CheckRow({ label, pass, detail, warn }: {
  label: string;
  pass: boolean;
  detail: string;
  warn?: boolean;
}) {
  const { colors } = useTheme();
  const icon = pass ? '✓' : '✗';
  const color = pass ? colors.success : warn ? colors.warning : colors.dangerStrong;
  return (
    <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: textSize.micro, lineHeight: 1.6 }}>
      <span style={{ color: colors.textMuted }}>
        <span style={{ color, marginRight: space.xs }}>{icon}</span>
        {label}
      </span>
      <span style={{ color: colors.textDim, fontSize: textSize.micro, fontWeight: 400 }}>{detail}</span>
    </div>
  );
}

function ActionButton({ label, disabled, onClick }: {
  label: string;
  disabled?: boolean;
  onClick?: () => void;
}) {
  // The muted-to-cyan hover this kept a `hovered` state for is exactly what
  // `--pa-btn-fg-hover` expresses, so the state and its handlers go and the
  // press give and focus ring arrive.
  const { colors } = useTheme();
  return (
    <Button size="legacy"
      colors={colors}
      variant="bare"
      type="button"
      disabled={disabled}
      onClick={onClick}
      style={{
        '--pa-btn-fg': disabled ? colors.textDim : colors.textMuted,
        '--pa-btn-fg-hover': colors.accentText,
        '--pa-btn-bg-hover': colors.fillHover,
        '--pa-btn-bg-active': colors.fillActive,
        '--pa-btn-pad': '5px 0',
        '--pa-btn-radius': '0',
        '--pa-btn-weight': 600,
        flex: 1,
        fontSize: textSize.micro,
        fontFamily: font.mono,
      } as CSSProperties}
    >
      {label}
    </Button>
  );
}
