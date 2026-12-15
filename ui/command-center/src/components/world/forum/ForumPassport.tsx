import { useContext } from 'react';
import { Button } from '../../common/Button';
import { useTheme } from '../../../styles/useTheme';
import { useOrchestratorName } from '../shared/useOrchestratorName';
import { DeviceEnrollments, enrollmentLabel, useDeviceEnrollments } from '../DeviceEnrollments';
import { openPersonaSettings } from '../IdentityUnlinked';
import { PassportRoom } from './passportRoom';

/** A saved enrollment and the current peer's live proof are independent.
 * The room snapshot does not identify which local group was selected. */
export function ForumPassport() {
  const { colors } = useTheme();
  const name = useOrchestratorName();
  const enrollments = useDeviceEnrollments();
  const context = useContext(PassportRoom);
  const room = context?.room;
  const connected = room?.phase === 'connected' && room.peerPresent;
  const proof = !connected ? 'No live peer'
    : room.trust === 'verified' ? 'Device verified'
    : room.trust === 'verifying' ? 'Checking device'
    : room.trust === 'failed' ? 'Verification failed' : 'Guest · unverified';

  return <div className="forum-passport" data-testid="forum-passport"
    data-tone={enrollments.records === 'unavailable' ? 'warn' : 'pending'}
    role="group" aria-label="Permagent identity">
    <div className="forum-passport-head">
      <span className="eyebrow">Permagent ID</span>
      <span className="forum-passport-status" data-testid="forum-passport-status">{enrollmentLabel(enrollments.records)}</span>
    </div>
    <div className="forum-passport-name">{name?.trim() || 'Your agent'}</div>
    <dl className="forum-passport-rows">
      <div><dt>Storage</dt><dd>This browser profile</dd></div>
      <div><dt>Room peer</dt><dd role="status">{proof}</dd></div>
      {connected && room.trust === 'verified' && room.peerAgent &&
        <div><dt>Peer agent</dt><dd><bdi>{room.peerAgent}</bdi></dd></div>}
    </dl>
    <p>Each group enrolls a device key. Only a live room can verify the other device’s key.</p>
    <DeviceEnrollments {...enrollments} />
    <Button size="legacy" colors={colors} variant="bare" className="forum-passport-more" flashSuccess={false}
      onClick={context?.openAgora ?? openPersonaSettings}>
      {context ? 'Open Agora' : 'Manage identity in Settings'}
    </Button>
  </div>;
}
