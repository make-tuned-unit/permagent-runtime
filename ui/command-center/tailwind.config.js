/** @type {import('tailwindcss').Config} */
/*
 * Design-system bridge: every color here is backed by a CSS custom property
 * synced from tokens.ts _syncCssVars(). Solid colors are stored as RGB channel
 * triplets (e.g. "11 18 32") so Tailwind's /NN alpha modifiers compose correctly.
 * Colors with intrinsic alpha (border, glow) are stored as full rgba values and
 * do NOT support further alpha modification — that's intentional.
 *
 * Source of truth: src/styles/tokens.ts  (ThemeColors, radius, type, font, duration)
 * Bridge:          src/styles/tokens.ts  (_syncCssVars, cssScaleVars)
 * Layout/spacing:  Tailwind utilities    (keep using freely)
 * Colors:          useTheme().colors      (preferred in new code)
 *
 * Radius, type, font family and motion (Liquid Glass phase 2, step A1) are
 * bridged the same way: each key below reads the `--pa-*` variable that
 * `cssScaleVars()` writes on <html>. The Tailwind KEYS are mapped by the
 * pixel value they had before the bridge, not by name — Tailwind's
 * `rounded-lg` is 8px, which is token `radius.md`, not `radius.lg` — so the
 * bridge itself moved nothing; later token changes now move these classes.
 * Every literal fallback must equal its token (styles/cssBridge.test.ts).
 */
export default {
  darkMode: 'selector',
  content: [
    "./index.html",
    "./src/**/*.{js,ts,jsx,tsx}",
  ],
  theme: {
    extend: {
      colors: {
        dark: {
          bg: 'rgb(var(--tw-dark-bg, 11 18 32) / <alpha-value>)',
          surface: 'rgb(var(--tw-dark-surface, 30 36 51) / <alpha-value>)',
          'surface-2': 'rgb(var(--tw-dark-surface-2, 38 45 63) / <alpha-value>)',
          border: 'var(--tw-dark-border, rgba(255,255,255,0.07))',
          text: 'rgb(var(--tw-dark-text, 255 255 255) / <alpha-value>)',
          muted: 'rgb(var(--tw-dark-muted, 138 148 166) / <alpha-value>)',
        },
        accent: {
          DEFAULT: 'rgb(var(--tw-accent, 0 213 255) / <alpha-value>)',
          dim: 'rgb(var(--tw-accent-dim, 0 213 255) / <alpha-value>)',
          glow: 'var(--tw-accent-glow, rgba(0, 213, 255, 0.15))',
        },
        status: {
          ok: 'rgb(var(--tw-status-ok, 52 211 153) / <alpha-value>)',
          warn: 'rgb(var(--tw-status-warn, 251 191 36) / <alpha-value>)',
          error: 'rgb(var(--tw-status-error, 255 180 162) / <alpha-value>)',
          info: 'rgb(var(--tw-status-info, 0 213 255) / <alpha-value>)',
        },
      },
      fontFamily: {
        sans: ['var(--pa-font-body, system-ui, -apple-system, BlinkMacSystemFont, "Helvetica Neue", sans-serif)'],
        display: ['var(--pa-font-display, system-ui, -apple-system, BlinkMacSystemFont, "Helvetica Neue", sans-serif)'],
        mono: ['var(--pa-font-mono, ui-monospace, "SF Mono", Menlo, monospace)'],
      },
      // Tailwind's own px values, re-pointed at the token that has that value.
      borderRadius: {
        DEFAULT: 'var(--pa-radius-xs, 4px)',
        md: 'var(--pa-radius-sm, 6px)',
        lg: 'var(--pa-radius-md, 8px)',
        xl: 'var(--pa-radius-lg, 12px)',
        '2xl': 'var(--pa-radius-xl, 16px)',
      },
      fontSize: {
        // text-xs was 12/16 = type.caption exactly (A1); caption is 12/15 now.
        // text-sm is type.body: Apple's Body 13/16 since C2 (was 14/21).
        xs: ['var(--pa-text-caption, 12px)', { lineHeight: 'var(--pa-leading-caption, 15px)' }],
        sm: ['var(--pa-text-body, 13px)', { lineHeight: 'var(--pa-leading-body, 16px)' }],
        // Role names, for the text-[Npx] codemod (Step D) to land on.
        'pa-display': ['var(--pa-text-display, 26px)', { lineHeight: 'var(--pa-leading-display, 32px)' }],
        'pa-title': ['var(--pa-text-title, 22px)', { lineHeight: 'var(--pa-leading-title, 26px)' }],
        'pa-heading': ['var(--pa-text-heading, 15px)', { lineHeight: 'var(--pa-leading-heading, 20px)' }],
        'pa-body': ['var(--pa-text-body, 13px)', { lineHeight: 'var(--pa-leading-body, 16px)' }],
        'pa-small': ['var(--pa-text-small, 13px)', { lineHeight: 'var(--pa-leading-small, 16px)' }],
        'pa-caption': ['var(--pa-text-caption, 12px)', { lineHeight: 'var(--pa-leading-caption, 15px)' }],
        'pa-micro': ['var(--pa-text-micro, 11px)', { lineHeight: 'var(--pa-leading-micro, 14px)' }],
        // The 10pt metadata roles (C2.2): only with a CAPTION_INKS colour.
        'pa-footnote': ['var(--pa-text-footnote, 10px)', { lineHeight: 'var(--pa-leading-footnote, 13px)' }],
        'pa-caption1': ['var(--pa-text-caption1, 10px)', { lineHeight: 'var(--pa-leading-caption1, 13px)' }],
        'pa-caption2': ['var(--pa-text-caption2, 10px)', { lineHeight: 'var(--pa-leading-caption2, 13px)' }],
      },
      transitionDuration: {
        DEFAULT: 'var(--pa-dur-fast, 120ms)',
        'pa-fast': 'var(--pa-dur-fast, 120ms)',
        'pa-base': 'var(--pa-dur-base, 200ms)',
        'pa-slow': 'var(--pa-dur-slow, 320ms)',
      },
      // Stacking layers by name (A7), same numbers as tokens.ts `z`.
      zIndex: {
        'pa-overlay': 'var(--pa-z-overlay, 10)',
        'pa-dock': 'var(--pa-z-dock, 80)',
        'pa-toast': 'var(--pa-z-toast, 125)',
        'pa-modal': 'var(--pa-z-modal, 120)',
        'pa-popover': 'var(--pa-z-popover, 130)',
      },
      transitionTimingFunction: {
        DEFAULT: 'var(--pa-ease-out, cubic-bezier(0.22, 1, 0.36, 1))',
        'pa-out': 'var(--pa-ease-out, cubic-bezier(0.22, 1, 0.36, 1))',
        'pa-smooth': 'var(--pa-ease-smooth, cubic-bezier(0.22, 1, 0.36, 1))',
        'pa-snappy': 'var(--pa-ease-snappy, cubic-bezier(0.34, 1.4, 0.64, 1))',
      },
    },
  },
  plugins: [],
}
