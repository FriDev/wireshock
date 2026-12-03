# WireShock Design Language — Aero Prism

**Aero Prism** is the unified brand, visual, and interaction design language for **WireShock** across the webmail client (`app.wireshock.com`, self-hosted instances) and the marketing & documentation site (`wireshock.com`).

---

## 1. Philosophy & World

**World: Spatial Liquid Glass & Optical Wires.**

Every mailbox is a beam of light carried on a hairline wire in its account color. WireShock is the optical prism where those wires meet—calm, weightless, and immediate.

Instead of flat, utilitarian rectangles separated by heavy borders, WireShock floats **frosted optical glass islands** over a serene atmospheric sky canvas. Depth comes from translucency, layered ambient light, 1px specular top/edge highlights, and soft diffused elevation—never loud neon, clutter, or visual noise.

### Core Principles
1. **Luminous Calm:** Airy surfaces, high contrast text, and zero unnecessary chrome. Glass exists to create effortless spatial hierarchy, not distraction.
2. **Optical Precision:** Crisp 1px specular highlights (`rgba(255, 255, 255, 0.85)` in light, `rgba(186, 224, 255, 0.16)` in dark) define edges like machined crystal.
3. **Speed You Can Feel:** Zero external web-font downloads (system UI stack only), GPU-friendly `backdrop-filter` glass, subtle `cubic-bezier(0.22, 1, 0.36, 1)` spring transitions, and instant feedback.
4. **Content Sovereignty:** Rich HTML emails and newsletters remain crystal-clear and isolated on high-contrast reading surfaces inside the glass shell.
5. **Every Mailbox Is First-Class:** Each account carries a luminous color wire—expressed through a vertical light-bar indicator on inbox rows, glowing status dots, and labelled pills. Never rely on color alone.

---

## 2. Brand & Logo System

### Name & Voice
- **Name:** **WireShock** — one word, capital `W` and capital `S`. Possessive: `WireShock's`.
- **Tagline:** *Email at the speed of thought.*
- **Hero Line:** *Every inbox. One fast place.*
- **Voice:** Confident, friendly, plain, privacy-forward. Concrete verbs, short sentences, honest security claims. Avoid hype, "AI magic", or dark-pattern urgency.

### Primary Mark — The Refracted W-Prism
The WireShock mark replaces literal envelope-and-bolt clipart with a precision-cut **folded optical prism**:
- **Geometry (`64×64` coordinate grid):**
  - Rounded squircle tile (`rx="16"`) filled with a deep-sapphire → cobalt → glacier-cyan gradient (`#0F2557 → #1D6BF3 → #06B6D4`) and a subtle 1.5px inner specular glass border (`white` at `34%` opacity).
  - **Left Optical Wing:** `M13 20L24.5 46L32 30.5L23 20H13Z` (bright frosted white → ice gradient).
  - **Right Optical Wing:** `M51 20L39.5 46L32 30.5L41 20H51Z` (sky ice → translucent cyan gradient).
  - **Central Prism Core:** `M32 16L37 29L32 42L27 29L32 16Z` (crisp white diamond refraction with an inner glacier-sky facet `M32 19L35.2 29L32 39L28.8 29L32 19Z`).
- Together, the two converging wings form both a stylized **`W`** and a crisp **envelope crease**, meeting at the luminous optical pulse in the center.

### Logo Variants
| Variant | File | Usage |
|---|---|---|
| Primary Mark | `logo-mark.svg` / `logo-mark-512.png` | App icon, favicon, header brand, avatars |
| Full-Bleed Square | `logo-mark-square.svg` / `aero-prism-apple-touch-icon.png` / `aero-prism-maskable-512.png` | iOS home screen, Android adaptive/maskable icons, app stores |
| Monochrome Dark | `logo-mark-mono-dark.svg` | Single-color light prints, stamps, watermarks (`#0B1324`) |
| Monochrome White | `logo-mark-mono-white.svg` / `badge-96.png` | Dark photography, OS notification badges (`#FFFFFF`) |
| Wordmark Lockups | `wordmark.svg`, `wordmark-on-dark.svg`, `wordmark-mono-*.svg` | Marketing banners, press kits, presentations (outlined Inter Bold, `-0.025em` tracking) |

### Clear Space & Sizing Rules
- **Clear space:** Maintain at least `25%` of the mark's height free on all four sides.
- **Minimum sizes:** `16px` for the mark (favicon), `96px` wide on screen (`25mm` in print) for the wordmark lockup.
- **Never:** Recolor the prism gradient arbitrarily, distort aspect ratio, add heavy neon outer glows, place the full-color tile on busy photography (use monochrome white), or typeset the lockup in a decorative font.

---

## 3. Color & Optical Material Tokens

Aero Prism is **Light-first** with a first-class **Deep Sapphire-Obsidian Dark Mode**. Dark mode is not an inversion—it is the same clear sky at midnight.

### Core Accents
| Token | Light | Dark | Role |
|---|---|---|---|
| `--accent` | `#1D6BF3` | `#38BDF8` | Primary focus, active states, links, interactive rings |
| `--accent-2` | `#06B6D4` | `#3B82F6` | Secondary prism gradient stop (`--accent → --accent-2`) |
| `--accent-hover` | `#1558D6` | `#60CAFF` | Hover state for solid cobalt/cyan actions |
| `--accent-text` | `#1558D6` | `#7DD3FC` | AA-compliant accent text on glass surfaces |
| `--accent-soft` | `rgba(29, 107, 243, 0.11)` | `rgba(56, 189, 248, 0.15)` | Active nav pills, selected rows, tag chips |
| `--accent-softer` | `rgba(29, 107, 243, 0.055)` | `rgba(56, 189, 248, 0.075)` | Subtle hover washes |
| `--spark` | `#06B6D4` | `#38BDF8` | Travelling optical pulse, "New" indicators, sync spark |
| `--spark-gold` | `#F59E0B` | `#FBBF24` | Pinned/starred warm highlight (used sparingly) |

### Atmospheric Canvas & Glass Surfaces
| Token | Light | Dark | Role |
|---|---|---|---|
| `--canvas-bg` | `linear-gradient(135deg, #E7EFFC 0%, #F4F7FD 44%, #E6F4F8 100%)` | `linear-gradient(135deg, #060B16 0%, #0A1224 48%, #071521 100%)` | Full-viewport ambient backdrop behind floating islands |
| `--orb-1` | `radial-gradient(circle at 12% 16%, rgba(56,189,248,0.28), transparent 44%)` | `radial-gradient(circle at 14% 16%, rgba(14,165,233,0.22), transparent 45%)` | Top-left glacier light bloom |
| `--orb-2` | `radial-gradient(circle at 86% 14%, rgba(29,107,243,0.20), transparent 46%)` | `radial-gradient(circle at 86% 18%, rgba(37,99,235,0.24), transparent 48%)` | Top-right cobalt light bloom |
| `--orb-3` | `radial-gradient(circle at 52% 94%, rgba(99,102,241,0.14), transparent 48%)` | `radial-gradient(circle at 50% 95%, rgba(6,182,212,0.14), transparent 50%)` | Bottom atmospheric depth wash |
| `--glass` | `rgba(255, 255, 255, 0.70)` | `rgba(16, 25, 44, 0.64)` | Primary floating islands (Sidebar, Mail List, Reader) |
| `--glass-strong` | `rgba(255, 255, 255, 0.86)` | `rgba(20, 32, 56, 0.80)` | Active message cards, modals, command palette, popovers |
| `--glass-subtle` | `rgba(255, 255, 255, 0.46)` | `rgba(255, 255, 255, 0.055)` | Search inputs, collapsed messages, capsule trays |
| `--glass-border` | `rgba(255, 255, 255, 0.86)` | `rgba(186, 224, 255, 0.16)` | Specular outer rim of floating glass islands |
| `--border` | `rgba(15, 23, 42, 0.08)` | `rgba(186, 224, 255, 0.10)` | Crisp internal hairlines and control borders |
| `--border-strong` | `rgba(15, 23, 42, 0.14)` | `rgba(186, 224, 255, 0.18)` | Stronger interactive control outlines |

### Ink & Semantic Palette
| Token | Light | Dark | Notes |
|---|---|---|---|
| `--text` | `#0B1324` | `#EDF4FF` | Primary ink (≥ 14:1 contrast) |
| `--text-2` | `#24324A` | `#C7D7EE` | Secondary reading body |
| `--muted` | `#51607A` | `#93A7C4` | Metadata, previews, labels (≥ 4.8:1 contrast) |
| `--faint` | `#7C8AA3` | `#647794` | Placeholders, disabled cues, subtle glyphs |
| `--success` | `#0F9D68` | `#34D399` | Synced / online / valid |
| `--warning` | `#D97706` | `#FBBF24` | Pinned / reconnect warning |
| `--danger` | `#E11D48` | `#FB7185` | Delete / spam / destructive errors |

### Multi-Account Wire Rotation
`#1D6BF3` (Cobalt) · `#06B6D4` (Glacier Cyan) · `#10B981` (Emerald) · `#F59E0B` (Amber) · `#6366F1` (Indigo) · `#EC4899` (Rose) · `#14B8A6` (Teal) · `#8B5CF6` (Violet)

---

## 4. Glass Material & Elevation System

Aero Prism uses **three distinct glass tiers** so surfaces never turn muddy:

1. **Tier 0 — Atmospheric Canvas:** Full-viewport ambient gradient + radial light orbs. Never holds readable text directly without a glass container.
2. **Tier 1 — Structural Island Glass (`--glass`):**
   - `backdrop-filter: blur(28px) saturate(180%)`
   - `border: 1px solid var(--glass-border)`
   - Light shadow: `0 18px 44px rgba(15, 34, 72, 0.09), 0 2px 8px rgba(15, 34, 72, 0.04), inset 0 1px 0 rgba(255, 255, 255, 0.95)`
   - Dark shadow: `0 22px 54px rgba(0, 0, 0, 0.48), inset 0 1px 0 rgba(255, 255, 255, 0.12)`
3. **Tier 2 — Elevated Floating Glass (`--glass-strong`):**
   - Used for open thread cards, command palette (`⌘K`), compose sheet, dialogs, dropdown menus, auth card, and floating mobile FAB/toolbars.
   - Higher opacity (`0.86` light / `0.80` dark) for effortless scanning over underlying UI.

**Reduced Transparency Fallback:** Under `@media (prefers-reduced-transparency: reduce)`, `--glass` and `--glass-strong` automatically promote to high-opacity solid surfaces (`#FFFFFF` / `#F5F8FD` in light, `#0E1626` / `#131E33` in dark) and `backdrop-filter` is disabled.

---

## 5. Typography

- **Primary Stack (Zero-Download System UI):**
  `-apple-system, BlinkMacSystemFont, "SF Pro Display", "Segoe UI Variable", "Segoe UI", Inter, Roboto, "Helvetica Neue", sans-serif`
- **Monospace Stack (Code, Keys, Server Addresses Only):**
  `ui-monospace, "SF Mono", "Cascadia Mono", Menlo, Consolas, monospace`
- **Scale & Hierarchy:**
  - **Marketing Display H1:** `clamp(2.75rem, 6vw, 5.25rem)`, weight `750`, tracking `-0.038em`, line-height `0.98`.
  - **App Pane Titles:** `17px–20px`, weight `720`, tracking `-0.025em`.
  - **App Body & Rows:** `13.5px–14px`, line-height `1.45`.
  - **Marketing Body:** `17px` (`1.0625rem`), line-height `1.6`, measure `≤ 72ch`.
  - **Tabular Numerals:** `font-variant-numeric: tabular-nums` required on all unread counters, timestamps, and metrics.

---

## 6. Geometry, Spacing & Layout Architecture

### Border Radii
- **Islands & App Frames:** `20px` (desktop floating panes, marketing showcase frame)
- **Cards, Sheets & Modals:** `16px` (open message cards, dialogs, auth card, command palette)
- **Controls, Inputs & Rows:** `11px–12px` (buttons, search pill, inbox rows, avatars `11px` squircle)
- **Small Chips & Keycaps:** `6px–8px`
- **Pills & Status Badges:** `999px` (full capsule)

### Desktop App Shell (Edge-to-Edge 3-Panel Glass Architecture)
- Full-bleed viewport (`padding: 0; gap: 0;`) with zero outer gaps and square, seamless panel edges separated by crisp `1px` optical hairlines.
- Progressive glass depth across the three panes over the atmospheric canvas:
  1. **Sidebar Panel (`248px`, `--glass-side`):** Most translucent frosted layer (`0.50` light / `0.56` dark) letting the atmospheric mist/sapphire aura glow softly through the rail. Holds brand header, gradient Prism Compose CTA (`#1D6BF3 → #06B6D4`), unified views, glowing-dot account wires, Everywhere folders, and Settings footer.
  2. **Mail List Panel (`392px`, `--glass-list`):** Medium frosted layer (`0.72` light / `0.70` dark) with title + unread count, frosted search bar, smart sections (`Pinned`, `People`, `Notifications`, `Newsletters`), and edge-to-edge message rows accented by a **3px luminous left-edge wire bar** in the account's color.
  3. **Thread Reader Panel (`1fr`, `--glass-reader`):** Cleanest, highest-legibility frosted layer (`0.84` light / `0.80` dark) with flat glass action toolbar, metadata pills, translucent collapsed message rows, elevated frosted open message card, and a crisp isolated canvas for rich HTML newsletters.

### Tablet & Mobile PWA (`<= 1099px` / `<= 767px`)
- Full-bleed edge-to-edge layout with zero horizontal overflow and `viewport-fit=cover` + `env(safe-area-inset-*)` padding.
- Minimum `44×44px` touch targets, `16px` minimum input font-size on mobile to prevent iOS auto-zoom.
- Glass slide-over navigation drawer, translucent sticky headers, swipe gestures, floating Prism gradient Compose FAB, and a bottom reader quick-action bar (`Trash`, `Reply`, `All`, `Forward`, `Archive` anchored on the far right for easy thumb reach).

---

## 7. Marketing Site (`wireshock.com`) Translation

The marketing site extends Aero Prism to editorial storytelling:
- **Hero:** Atmospheric prism sky (`--canvas-bg` + soft radial blooms), bold tight-tracked headline with cobalt→glacier gradient accent on the second line, overhead optical wires (`1.6px` translucent-lit hairlines in cobalt, cyan, emerald, amber) converging at a glowing optical junction node on the **floating frosted glass app mockup**.
- **Header:** Sticky frosted glass bar (`blur(22px) saturate(180%)`) with crisp hairline reveal on scroll.
- **Content Cards & Docs:** Edition comparison columns, privacy pledge cards, offline toggle demo, OAuth console form mockups, FAQ accordions, and code blocks all render as Tier 1/Tier 2 frosted glass cards with specular borders.
- **Guides & Reading Pages:** Sticky frosted Table of Contents alongside calm, high-contrast prose.

---

## 8. Motion & Accessibility

- **Timing Function:** `--ease: cubic-bezier(0.22, 1, 0.36, 1)` for panels, drawers, sheets, and hover elevation (`150ms–240ms`).
- **Authored Moments:** One optical light pulse travelling a wire into the inbox on the hero, subtle pulse on boot splash, smooth active pill glides. Never constant distracting animation.
- **Reduced Motion:** `@media (prefers-reduced-motion: reduce)` disables all non-essential animations and transitions.
- **Contrast & Focus:** All primary/secondary text maintains ≥ 4.5:1 contrast in both Light and Dark glass modes (large text ≥ 3:1). Visible focus rings use `2px solid var(--accent)` with `2px–3px` offset.
