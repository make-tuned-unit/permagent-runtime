import { createRoot } from 'react-dom/client';
import { ForumView } from './ForumView';
import { observeForumStartup, type ForumStartupSample } from './forumStartup';
import '../../../index.css';
// `?worldProfile=1` records every startup slice (name, start, ms) on window.__forumSlices for profiling runs.
if (new URLSearchParams(window.location.search).has('worldProfile')) {
  const slices: ForumStartupSample[] = [];
  (window as unknown as { __forumSlices: ForumStartupSample[] }).__forumSlices = slices;
  observeForumStartup(sample => { slices.push(sample); });
}
createRoot(document.getElementById('root')!).render(<ForumView />);
