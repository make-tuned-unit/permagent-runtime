import { memo, useId } from 'react';
import { useTheme } from '../../styles/useTheme';
import './homeHorizon.css';

// One family of projected rings, computed once. No canvas, timers or random
// coordinates. The foreground rim rolls through the hollow centre at the fold.
const contours = Array.from({ length: 52 }, (_, i) => {
  const u = i / 51;
  const path = Array.from({ length: 113 }, (_, j) => {
    const t = j * Math.PI / 56;
    const r = 46 + u * 109 + 14 * Math.sin(3 * t + u * 4);
    const x = 206 + r * Math.cos(t) + 36 * Math.sin(2.8 * u);
    const y = 138 + .57 * r * Math.sin(t) - .29 * r * Math.cos(t) + 30 * Math.sin(2 * t + u * 5);
    return x.toFixed(1) + ',' + y.toFixed(1);
  });
  return 'M' + path.join('L') + 'Z';
});

export const HomeHorizon = memo(function HomeHorizon({ active, stale }: { active: boolean; stale: boolean }) {
  const id = useId().replace(/:/g, '');
  const { colors } = useTheme();
  return (
    <svg aria-hidden="true" focusable="false" className="pa-home-horizon" viewBox="0 0 440 280"
      data-moving={active && !stale} style={{ opacity: stale ? .38 : .94 }}>
      <defs>
        <linearGradient id={id} x1="0%" y1="82%" x2="100%" y2="15%">
          <stop stopColor={colors.cyan} stopOpacity=".1" />
          <stop offset=".33" stopColor={colors.accentText} />
          <stop offset=".62" stopColor={colors.cyan} />
          <stop offset=".84" stopColor={colors.text} />
          <stop offset="1" stopColor={colors.warning} stopOpacity=".5" />
        </linearGradient>
      </defs>
      <g fill="none" stroke={`url(#${id})`} strokeWidth=".95">
        {contours.map((path, i) => <path key={i} d={path} opacity={.38 + .5 * Math.sin(i / 52 * Math.PI)} />)}
      </g>
    </svg>
  );
});
