import { createContext } from 'react';

/**
 * Is the text below printed ON GLASS (or on the glass field itself)?
 *
 * `<GlassView>` and `<Card>` provide `true`; `<SolidPlane>` provides `false`.
 * `useTheme()` reads it and, when true, returns the theme's colours with the
 * secondary inks swapped for the on-glass ink (`GLASS_INK`, tokens.ts
 * `getOnGlassColors`). So a component inside a glass card needs no change: it
 * keeps calling `useTheme()` and its `colors.textMuted` is already the ink that
 * holds 4.5:1 on glass, while the same component inside a reading plane keeps
 * the tuned colour. Only the secondary inks differ; every other token is shared.
 */
export const OnGlassContext = createContext(false);
