import { FiHardDrive, FiGlobe } from 'react-icons/fi';
import { StepFrame } from './StepFrame';

export function StepWelcome({ onNext }: { onNext: () => void }) {
  return (
    <StepFrame
      title="Set up your workspace"
      why="Choose the model your agent uses, the folders it can work in and how it remembers your work."
      primary={{ label: 'Get started', autoFocus: true }}
      onPrimary={onNext}
      width={560}
    >
      <dl className="pa-setup-privacy">
        <div>
          <dt><FiHardDrive aria-hidden />Stored on your Mac</dt>
          <dd>Your chats, memory and settings live in <code>~/.permagent</code>. API keys stay in your keychain or password manager. Usage analytics are off by default.</dd>
        </div>
        <div>
          <dt><FiGlobe aria-hidden />Connected services</dt>
          <dd>A hosted model receives the messages it processes. A local model processes them on your Mac. If you enable web search, the search service receives your queries.</dd>
        </div>
      </dl>
    </StepFrame>
  );
}
