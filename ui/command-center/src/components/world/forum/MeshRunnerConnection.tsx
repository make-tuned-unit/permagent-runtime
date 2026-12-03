import { useEffect, useRef, useState } from 'react';
import { Button } from '../../common/Button';
import { Select, TextField } from '../../common/Field';
import { useTheme } from '../../../styles/useTheme';
import { LocalMeshSplitExecutor } from '../../../services/localMeshSplitExecutor';
import type { MeshRoomController } from './meshRoom';

const stageResources = '/Applications/Permagent.app/Contents/Resources/mesh-stage';

function shellQuote(value: string) {
  return "'" + value.replace(/'/g, "'\\''") + "'";
}

export function MeshRunnerConnection({ room }: { room: MeshRoomController }) {
  const { colors } = useTheme();
  const [code, setCode] = useState('');
  const [connectedRole, setConnectedRole] = useState('');
  const [error, setError] = useState('');
  const [role, setRole] = useState('rank0');
  const [busy, setBusy] = useState(false);
  const lifecycle = useRef(0);
  const attached = useRef(false);
  useEffect(() => {
    return () => {
      lifecycle.current++;
      if (attached.current) room.configureSplitExecutor(null);
      attached.current = false;
    };
  }, [room]);

  async function connect() {
    const generation = lifecycle.current;
    setError('');
    const match = /^(rank[01])\.([a-zA-Z0-9_-]{43})$/.exec(code.trim());
    if (!match) { setError('Enter the complete code printed by your Mesh runner.'); return; }
    setBusy(true);
    try {
      const runner = new LocalMeshSplitExecutor('http://127.0.0.1:' + (match[1] === 'rank0' ? '39841' : '39842'), match[2]);
      const description = await runner.describe();
      if (generation !== lifecycle.current) return;
      if (description?.role !== match[1]) throw new Error();
      room.configureSplitExecutor(runner);
      attached.current = true;
      setConnectedRole(match[1] === 'rank0' ? 'layers 1–15' : 'layers 16–30');
      setCode('');
    } catch {
      if (generation === lifecycle.current) setError('Check that the runner is open on this device and the connection code is current.');
    } finally {
      if (generation === lifecycle.current) setBusy(false);
    }
  }

  const appOrigin = window.location.protocol === 'tauri:'
    ? `tauri://${window.location.host}` : window.location.origin;
  const installer = `python3.12 -B "${stageResources}/install_stage.py"`;

  return <details className="forum-enrollment-task">
    <summary>Model runner on this device</summary>
    {connectedRole ? <>
      <p role="status">SmolLM2 135M · {connectedRole}</p>
      <Button size="small" colors={colors} flashSuccess={false} onClick={() => {
        room.configureSplitExecutor(null); attached.current = false; setConnectedRole('');
      }}>Disconnect runner</Button>
    </> : <>
      <TextField label="Runner connection code" value={code} type="password" autoComplete="off"
        spellCheck={false} maxLength={60} onChange={event => setCode(event.target.value)}
        onKeyDown={event => { if (event.key === 'Enter' && !busy && code.trim()) void connect(); }} error={error || undefined} />
      <Button size="small" colors={colors} flashSuccess={false} disabled={!code.trim() || busy} onClick={() => void connect()}>
        {busy ? 'Connecting…' : 'Connect runner'}
      </Button>
      <details className="forum-runner-setup"><summary>Start a runner</summary>
        <p>On each Apple Silicon Mac, run the install command in Terminal with native Python 3.12 and at least 2 GiB of free disk space.</p>
        <p><code>{installer} install</code></p>
        <label>Runner role{' '}
          <Select value={role} onChange={event => setRole(event.target.value)}>
            <option value="rank0">Initiating Mac · layers 1–15</option>
            <option value="rank1">Accepting Mac · layers 16–30</option>
          </Select>
        </label>
        <p>Run the start command in Terminal. Enter the connection code it prints on this Mac.</p>
        <p><code>{installer} start --role {role} --app-origin {shellQuote(appOrigin)}</code></p>
        <p>App origin <code>{appOrigin}</code></p>
        <p>For manual setup, see <code>{stageResources}/README.md</code>. The manual entry point is <code>{stageResources}/runner.py</code>. If you moved the app, adjust these paths.</p>
      </details>
    </>}
  </details>;
}
