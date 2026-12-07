# Desktop Browser UI/UX Design Specification
## Zen-Inspired | System-Aware OLED Black | Minimalist | Production-Quality

## 1. Project Vision

Design a premium desktop web browser interface inspired by the design philosophy and user experience of **Zen Browser**.

The browser should feature:
- Vertical tabs.
- Workspace organization.
- A compact and carefully designed navigation toolbar.
- A collapsible sidebar.
- A clean, distraction-free browsing viewport.
- Native-feeling interface elements.
- A sophisticated system-aware appearance.
- Thoughtful, consistent spacing and typography.

The objective is to create a browser that looks like an actual, professionally designed desktop application—not an AI-generated concept, generic SaaS dashboard, or experimental futuristic interface.

Take inspiration from Zen Browser's layout and interaction philosophy without directly copying its interface.

### Critical design philosophy

**Restraint is more important than decoration.**

Every visible element must serve a functional or navigational purpose. Do not add components merely to make the interface look more elaborate.

The browser should look clean, intentional, and visually balanced.

Avoid trying to make the interface look impressive through excessive visual effects. Its quality should come from excellent proportions, typography, spacing, alignment, and consistency.

---

## 2. Strict Design Requirements

These requirements take priority over decorative or creative design decisions.

### A. Absolutely avoid the generic AI-generated aesthetic

Do not create an interface that looks like a typical AI-generated website, SaaS dashboard, or Dribbble concept.

Specifically avoid:

- Excessive purple or blue gradients.
- Neon glowing borders.
- Glowing buttons and icons.
- Random glassmorphism.
- Excessive backdrop blur.
- Floating cards everywhere.
- Unnecessary decorative containers.
- Oversized rounded rectangles.
- Excessive use of shadows.
- Randomly scattered visual elements.
- Decorative background patterns.
- Unnecessary illustrations.
- Giant headings inside the browser interface.
- Excessive accent colors.
- Unnaturally large spacing between related components.
- Inconsistent icon styles.
- Making every single element a separate card.
- Excessive use of pills and badges.

Do not imitate the visual style of an AI-generated SaaS landing page.

The application should resemble a mature desktop browser developed by an experienced product design team.

### B. Avoid messy and overcrowded layouts

Maintain a clear visual hierarchy at all times.

- Do not display unnecessary controls.
- Do not show every browser feature simultaneously.
- Do not introduce multiple competing toolbars.
- Keep related functionality grouped together.
- Maintain consistent alignment across the application.
- Use whitespace intentionally.
- Separate unrelated sections without introducing excessive borders.
- Avoid unnecessary labels when icons or established browser conventions are sufficient.
- Do not duplicate functionality in different parts of the interface.
- Keep secondary functionality inside appropriate menus.
- Avoid excessive nesting of menus and panels.

The interface should remain readable and understandable even when many tabs are open.

### C. Do not overdesign

Do not introduce design elements without a clear reason.

For example, do not place bookmarks, history, downloads, and extensions inside four separate floating cards when a simple navigation section would work better.

Do not turn every settings option into an individual card.

Do not use a different background shade for every component.

Use a small, controlled set of surfaces and reuse them consistently.

---

## 3. System-Aware Appearance and OLED Theme

This is a critical requirement.

**The browser must follow the operating system's appearance preference by default.**

It must not permanently force dark mode.

### System theme behavior

The default appearance setting must be:

**Follow System Theme**

The browser should automatically detect the operating system's light/dark appearance preference.

Expected behavior:

- When the operating system is in dark mode, the browser automatically uses its OLED Black dark appearance.
- When the operating system is in light mode, the browser automatically uses a carefully designed light appearance.
- When the operating system's appearance changes, the browser should update its interface automatically without requiring a restart.
- Theme transitions should be subtle and should not cause layout shifts or flashing.

The browser should expose an appearance selector with the following options:

1. Follow System — default.
2. OLED Black.
3. Dark.
4. Light.

Manual selection should override automatic system detection until the user selects Follow System again.

### OLED Black appearance

When dark mode is active through the system preference or manual selection, use a true OLED-friendly black interface.

The main application background must be:

`#000000`

Use actual black for large background surfaces wherever appropriate, particularly:

- Main application background.
- Sidebar background.
- Empty browser viewport.
- Browser frame.
- New-tab background.

Do not replace OLED black with generic dark gray.

However, do not make every component indistinguishable from the background.

Introduce a small number of carefully selected charcoal surfaces to establish depth and hierarchy.

Suggested dark palette:

| Purpose | Color |
|---|---|
| Primary background | `#000000` |
| Sidebar background | `#050505` |
| Secondary surface | `#0B0B0B` |
| Elevated surface | `#111111` |
| Hover background | `#191919` |
| Active tab background | `#202020` |
| Primary text | `#F2F2F2` |
| Secondary text | `#A1A1AA` |
| Muted text | `#71717A` |
| Subtle borders | `#242424` |
| Focus indicator | System accent color |

Do not introduce unnecessary bright accents.

### Light appearance

The light theme must be designed with the same level of care as the dark theme.

Use:
- Clean off-white backgrounds.
- Restrained neutral-gray surfaces.
- Dark readable typography.
- Subtle separators.
- Carefully controlled contrast.

Do not simply invert the dark theme's colors. The light appearance must feel intentionally designed.

### Accent colors

Prefer the operating system's accent color where practical.

Allow optional accent customization through settings.

Accent colors should be used sparingly for:
- Keyboard focus.
- Selected workspace indicators.
- Active interface states.
- Small interactive indicators.

Do not use accent colors as large background fills.

### Theme consistency

All browser components must follow the selected appearance:

- Sidebar.
- Tabs.
- Toolbar.
- Address bar.
- Context menus.
- Settings.
- New-tab page.
- Split view.
- Tooltips.
- Dialogs.
- Floating panels.

Never allow a component to retain a different theme unintentionally.

---

## 4. Overall Layout

Use a desktop-first application layout.

The initial design target is 1920 × 1080, but the interface must work correctly at 1366 × 768 and other common desktop resolutions.

The application should consist of three main areas:

1. Left sidebar.
2. Top navigation toolbar.
3. Main web viewport.

### Layout principles

- The web viewport should receive the majority of the available space.
- The sidebar should remain visually compact.
- The navigation toolbar should not consume excessive vertical space.
- The application should avoid unnecessary horizontal and vertical dividers.
- Related elements should align consistently.
- The overall composition should look balanced at different window sizes.

Do not use a dashboard-style layout.

The browser must look like a browser.

---

## 5. Vertical Sidebar

The vertical sidebar is the main navigation component.

Its design should be inspired by Zen Browser.

### Expanded sidebar

Suggested width: 240–260 px.

The sidebar should contain four logical sections.

#### A. Workspace selector

Position this at the top.

Provide support for multiple workspaces, including example workspaces such as:

- Personal.
- Work.
- Development.
- Research.
- Entertainment.

Each workspace should have:
- A small icon.
- A readable name.
- A subtle selected state.
- An optional accent color.

Include a workspace switching control and workspace management menu.

Do not make workspace selection look like a large dashboard card.

Keep it compact and integrated into the sidebar.

#### B. Essential tabs

Provide a dedicated section for pinned websites or frequently accessed pages.

Examples:
- YouTube.
- GitHub.
- Gmail.
- Google Drive.
- ChatGPT.

Each entry should display:
- Website favicon.
- Optional title.
- Optional notification indicator.

Essential tabs should remain visually distinct from regular tabs without introducing an entirely different visual style.

#### C. Open tabs

Display open tabs vertically beneath the essential tabs.

Each tab should contain:
- Website favicon.
- Page title.
- Optional loading indicator.
- Optional audio indicator.
- Close button on hover.

Tab states:

- **Normal:** Transparent background with secondary text.
- **Hovered:** Subtle charcoal background.
- **Active:** Clearly distinguishable background and brighter text.
- **Muted:** Small audio-muted indicator.
- **Loading:** Subtle loading animation.
- **Unresponsive:** Small warning indicator.

Recommended height: 38–42 px.

Long titles should be truncated intelligently.

Tabs should scroll independently when necessary.

Avoid overly large tab rows and unnecessary borders around individual tabs.

#### D. Sidebar bottom controls

Place secondary browser navigation at the bottom.

Include:
- Bookmarks.
- History.
- Downloads.
- Extensions.
- Settings.

Use consistent line icons.

Keep the bottom navigation compact.

### Collapsed sidebar

Support a compact sidebar approximately 58–68 px wide.

In this mode:
- Hide text labels.
- Display workspace icons.
- Display tab favicons.
- Keep essential controls accessible.
- Show tooltips on hover.

The sidebar must transition smoothly between expanded and collapsed states.

---

## 6. Navigation Toolbar

Create a compact navigation toolbar inspired by Zen Browser.

### Left section

Include:
- Back.
- Forward.
- Refresh/Stop.

Use compact buttons with consistent dimensions.

### Address bar

This should be the primary visual component of the toolbar.

Use a centered, moderately rounded address field.

Suggested dimensions:
- Height: 38–42 px.
- Border radius: 10–14 px.
- Subtle border.
- Background matching the selected theme's surface palette.

Inside it, display:
- Security/site information indicator.
- Current URL or search query.
- Bookmark control.
- Clear-text control while editing.

When focused:
- Provide a subtle focus indicator.
- Maintain good contrast.
- Display suggestions below the address bar.

Do not use excessive glow or animated borders.

### Right section

Include only the most relevant controls:
- Split view.
- Extensions.
- Downloads.
- Media controls when relevant.
- Browser menu.

Keep less frequently used functionality inside the browser menu.

Avoid cramming too many icons into the toolbar.

---

## 7. Address Bar Suggestions

Design a compact, well-organized suggestion dropdown.

Group suggestions logically:

- Search suggestions.
- Browsing history.
- Bookmarks.
- Open tabs.
- Suggested browser actions.

Each entry may include:
- Relevant icon.
- Title.
- Secondary description.
- Optional keyboard shortcut.

The dropdown should have a clear visual hierarchy.

Use one cohesive panel rather than multiple disconnected cards.

Highlight the currently selected suggestion subtly.

---

## 8. Compact Mode

Support a compact browsing mode inspired by Zen Browser.

When enabled:
- Hide the sidebar.
- Minimize or hide the navigation toolbar.
- Maximize the website viewport.
- Reveal browser controls when the pointer approaches the appropriate screen edge.

The controls should appear as an unobtrusive interface overlay.

Avoid permanently occupying valuable webpage space.

Make it obvious how the hidden controls can be accessed.

---

## 9. New Tab Page

Create a minimalist new-tab experience.

The page should look like part of the browser, not a separate productivity dashboard.

### Main composition

Center a search/address field with a restrained layout.

Include:
- Small browser logo.
- Optional date and time.
- Search field.
- Frequently accessed websites.

The search field should be approximately 500–600 px wide on desktop.

### Website shortcuts

Display approximately 6–8 shortcuts.

Each shortcut should use:
- Website favicon.
- Short title.
- Subtle hover state.

Avoid colorful tiles and oversized shortcut cards.

### Optional widgets

Widgets such as weather, recent pages, and bookmarks should be optional and disabled or unobtrusive by default.

Do not turn the new-tab page into a collection of unrelated cards.

The primary purpose is to provide quick access to browsing.

---

## 10. Split View

Support a visually polished split-view layout.

Design the appearance of:
- Two side-by-side pages.
- Two vertically stacked pages.
- Multi-panel layouts.

Requirements:
- Subtle dividers.
- Clearly identifiable active pane.
- Resizable pane boundaries.
- Minimal contextual controls.
- Consistent spacing.

Avoid decorative frames around each webpage.

The pages should feel like part of the same browser window.

---

## 11. Tab Preview

Design a lightweight tab-preview component.

When activated, it should show:
- Website favicon.
- Page title.
- Page thumbnail.
- Optional close or open control.

Use a compact floating panel.

Do not make the preview oversized.

Avoid excessive shadows and floating-window decoration.

---

## 12. Context Menus

All context menus must follow one consistent design system.

Examples:
- Tab menu.
- Workspace menu.
- Address bar menu.
- Page menu.
- Sidebar menu.
- Main browser menu.

### Context menu visual requirements

- Compact spacing.
- Consistent icon alignment.
- Clear text hierarchy.
- Subtle separators.
- Restrained hover backgrounds.
- Keyboard shortcuts aligned on the right.

Example:

- New Tab — `Ctrl+T`
- New Window
- ---
- Pin Tab
- Move to Workspace ›
- Duplicate Tab
- Split View ›
- ---
- Mute Tab
- Reload
- Copy Link
- ---
- Close Tab — `Ctrl+W`

Do not make context menus unnecessarily large or decorative.

---

## 13. Settings Interface

Settings should open within the main browser viewport.

Use a simple two-column layout:
- Settings navigation on the left.
- Main settings content on the right.

Avoid building a settings dashboard filled with cards.

### Settings categories

1. General.
2. Appearance.
3. Themes.
4. Sidebar.
5. Workspaces.
6. Tabs.
7. Address Bar.
8. Privacy.
9. Extensions.
10. Keyboard Shortcuts.
11. Advanced.

### Appearance settings

Include:
- Follow System Theme.
- OLED Black.
- Dark.
- Light.
- Accent Color.
- Sidebar Width.
- Interface Density.
- Corner Radius.
- Animation Preferences.
- Compact Mode.

Show a small and useful preview of appearance changes.

Make settings controls consistent:
- Toggles for binary settings.
- Sliders for continuous values.
- Dropdowns for selection.
- Color selectors for accent customization.

Do not create unnecessary cards for every setting.

---

## 14. Typography and Icons

### Typography

Use a professional system-compatible typeface.

Preferred fonts:
- Inter.
- Geist.
- SF Pro.
- Segoe UI Variable.

Typography should be consistent and appropriately sized.

Avoid:
- Oversized titles.
- Excessive font weights.
- Inconsistent text sizes.
- Decorative typography.
- Unnecessarily tiny labels.

### Icons

Use a single consistent icon family, preferably Lucide.

Requirements:
- Consistent stroke weight.
- Consistent sizing.
- Proper alignment.
- Clear recognizable symbols.

Suggested sizes:
- Toolbar: 16–19 px.
- Sidebar: 17–20 px.
- Menus: 16 px.

Avoid mixing outlined icons, filled icons, emojis, and unrelated icon sets.

---

## 15. Spacing and Component Consistency

Establish a strict spacing system and use it across the entire application.

Suggested spacing scale:
- 4 px: Small internal spacing.
- 8 px: Closely related elements.
- 12 px: Standard component spacing.
- 16 px: Section spacing.
- 24 px: Larger section separation.
- 32 px: Major layout separation.

Maintain consistent:
- Button dimensions.
- Tab heights.
- Border radii.
- Icon alignment.
- Text alignment.
- Component padding.
- Menu spacing.
- Section headers.

Do not randomly change dimensions between components.

A component should not look like it came from a different application.

Use rounded corners selectively. Not every component needs a large radius.

---

## 16. Animations and Interactions

Animations should be subtle, responsive, and functional.

Suggested transition duration:
- Hover states: 100–150 ms.
- Menus: 120–180 ms.
- Sidebar: 180–240 ms.
- Workspace transitions: 150–220 ms.

Implement visual feedback for:
- Hover.
- Active state.
- Focus.
- Selection.
- Disabled state.
- Loading state.

Avoid:
- Bouncing effects.
- Excessive scaling.
- Neon animations.
- Flashing indicators.
- Unnecessary parallax.
- Long transitions.
- Animations that interfere with usability.

Respect the operating system's reduced-motion preference.

---

## 17. Responsive Behavior

The browser should adapt intelligently to the available window size.

### Large desktop

- Expanded sidebar.
- Full navigation controls.
- Spacious webpage viewport.

### Laptop

- Slightly narrower sidebar.
- Compact toolbar.
- Efficient use of horizontal space.

### Narrow window

- Automatically collapse the sidebar.
- Reduce secondary toolbar controls.
- Keep the address bar usable.
- Move secondary actions into overflow menus.

Do not simply scale every element down.

Reorganize the layout based on available space.

---

## 18. Design Validation Checklist

Before considering the interface complete, evaluate it against these requirements.

### Visual quality
- Does it look like a professionally designed desktop application?
- Does it avoid the generic AI-generated aesthetic?
- Is the design restrained rather than overdecorated?
- Are typography and spacing consistent?
- Is there a clear visual hierarchy?

### OLED behavior
- Is the dark appearance genuinely OLED black (`#000000`)?
- Does the browser follow the operating system theme by default?
- Does light mode remain properly designed?
- Are theme transitions smooth?

### Layout quality
- Is the sidebar properly proportioned?
- Is the toolbar compact?
- Does the webpage receive enough space?
- Does the interface remain usable with many tabs?
- Are elements properly aligned?

### Interaction quality
- Are hover, focus, selected, and disabled states consistent?
- Are menus easy to understand?
- Are animations restrained?
- Are controls accessible and discoverable?

### Consistency
- Do all components belong to the same design system?
- Are there unnecessary borders or cards?
- Are there duplicate controls?
- Is any element present purely for decoration?

---

## 19. Final Design Direction & Priorities

The final browser combines:
- Zen Browser's vertical-tab and workspace philosophy.
- Arc Browser's attention to browsing ergonomics.
- Linear's disciplined interface design.
- Native desktop application conventions.
- A system-aware OLED Black appearance.

Priorities, in order:
1. Main browser window proportions.
2. Vertical sidebar and tab organization.
3. Navigation toolbar and address bar.
4. System-aware OLED Black and Light appearances.
5. New-tab experience.
6. Context menus and floating panels.
7. Split view.
8. Settings and customization.

Progress is tracked in [progress/ui.json](../progress/ui.json) (`ui-v1`).
