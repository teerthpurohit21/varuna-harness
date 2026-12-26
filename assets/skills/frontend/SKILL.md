---
name: frontend
description: Build, restyle, fix or review any user interface the way this user wants it. Use for app screens, dashboards, tables, forms, settings, landing pages, React or CSS work, slow pages, and any complaint that a screen looks off, empty, cluttered or AI-made. Load it before the first UI edit.
---

# Frontend

Made from the user's own corrections over hundreds of UI prompts, plus the best of five design
skills. Notes such as "asked constantly" say how often a rule had to be repeated.

**Order of authority.** The user's words in this task, then the product that already exists, then
section 1, then the craft checks, then any other skill. A reference the user gives (screenshot,
site, video) counts as their words: match it closely, including layout and colour.

**Pick the kind of surface first.** It settles most later arguments.

- **Product screen:** people work in it every day. Goal: fast, dense, familiar, quiet. This is the
  default and the usual case.
- **Marketing page:** a visitor decides something. Goal: one clear offer with its own character.
- A tool's landing page is marketing. A sign-in, pricing, docs or keys page inside a product follows
  the product.

## 1. The user's taste

### Look and structure

1. **Make it look like what they already have.** Asked constantly, more than anything else. Before
   writing a component, open the nearest finished screen in the product (or the sister product they
   name) and copy its header, row height, chips, side panel, dialog, type sizes and spacing. Reuse
   its components, do not imitate them. People should not notice they moved to another tool. A new
   look is wrong unless they ask for one.
2. **Copy the behaviour too, not just the paint.** A new variant needs the same filters, steps and
   saving as the screen in use. Lookalikes with missing features were sent back many times.
3. **Clean means less on the screen.** Asked many times. The first screen shows what is needed to
   choose; the rest appears on click. Cut repeated facts, helper sentences, counters nobody uses and
   columns that can sit as a second line under the name.
4. **Compact, not big.** A repeated complaint. Small boxes, one-line rows, no hero-sized headings.
5. **Use the whole window.** Asked several times in a row on one screen until fixed. A product screen
   has no empty canvas on the left and right and no small card floating in the middle. Tables span
   the page. Prose and forms still keep a readable width inside that layout.
6. **Straight edges, equal boxes, enough gap.** Alignment slips are noticed at once. Boxes of the
   same kind have the same size. Filter bars, headers and rows share one left edge. Expanding a row
   indents the child table, never the parent name.
7. **Left-align everything in tables, numbers included.** Asked for explicitly, everywhere. Use
   tabular figures so digits still line up.
8. **One job per page, few tabs.** Do not add a tab for another view of the same data; add a filter.
   Give a truly separate thing its own page, and split a crowded page into steps or pages.
9. **No left sidebar unless the product has one.** Rejected more than once. Use a home screen of
   cards plus a back button, or whatever navigation exists.

### Colour

10. **Colour must mean something, and there must be some.** Plain grey screens were called boring;
    strong ones were called too much. Land in the middle first time: neutral surfaces, with status
    colour in soft tints on chips, checks and whole rows. In the user's words, don't go overboard.
11. **One convention everywhere.** Green is good or done, amber needs a look, red is blocked or
    failed, blue is information, grey is not started. A tag has the same colour on every screen. Ask
    what the colour should be based on if it is not obvious; colouring by the wrong field was
    rejected.
12. **Light by default for a new product,** unless the product they point to is dark.

### Tables, details and flow

13. **Every list gets sort, filter, search and paging without being asked.** Asked constantly.
    Sorting is by clicking the column heading. Filters are dropdowns, multi-select where it helps,
    with date presets (today, last 7 days, last 30 days). A dropdown with many choices needs typing
    to search and its own scroll. Default the owner filter to the signed-in person, with an
    "everyone" choice.
14. **If it looks clickable, it is.** Rows, names, counts and tags open something. A count opens the
    list it counted.
15. **Clicking a record opens a side panel** with the full profile in sections, beside the list. If
    the content does not fit well there, use a full page. Use a dialog for a short task, a stepped
    send or approve flow, or the full text of a message. Avoid tall dropdown sections inside rows.
16. **Long text sits in a small scrolling box** showing the first lines, with a button for the full
    view. Never let one long message push the page down.
17. **Back returns to where they were,** with filters, page and scroll kept. Losing filters on back
    was reported as a bug. Put Back on the left and the main action on the right.
18. **Bulk first.** If something can be done to one row it will be done to two hundred. Give tick
    boxes, one action bar and "Save (n)". Opening each record to repeat an action was a loud
    complaint.
19. **Show before sending.** Anything that leaves the system gets a preview with every field editable
    (to, copy, subject, body with formatting, attachments). For several at once, step through them
    with Next.
20. **Do the work for them.** Fill in what is already known, preselect the likely choice, detect the
    owner from the sign-in, and ask only for what is missing. Everything filled in stays editable.

### Truth and explanation

21. **Every number comes from the backend.** Repeated with real frustration. No sample rows, no
    hardcoded figures, no figures computed twice in the browser. If data is missing, say so or leave
    the element out.
22. **Zero and blank must explain themselves.** "Why is this empty?" came up again and again.
    Tell apart: nothing exists, filtered out, not loaded yet, failed, not checked. A field that can
    only ever be zero is removed.
23. **Unknown is not a failure and not a full score.** Show "Not scored" or "Check by hand" in amber,
    never red, never 100.
24. **Say why.** A ranked list shows the rule behind the order. A tag explains itself on hover and on
    keyboard focus. A greyed-out button says what is missing.
25. **Never show the same thing twice.** Two buttons with one label, a repeated name, two "owner"
    fields or the same person in two rows are all bugs.

### Speed

26. **Fast above all.** Asked constantly. A tab should open in under a second, right after a deploy
    too. Fetch one page of 15 to 25 rows from the server, never the whole table.
27. **Load once, together.** Do not let half a screen appear and then the other half jump in. Request
    in parallel and reserve the space.
28. **Fetch ahead, politely.** Start loading a heavy record when the pointer settles on its link or
    it gets focus, once, and cache it. Load likely next pages when idle. A click always goes first.
    Never fetch on every hover or scroll event.
29. **Always show progress.** Asked many times. A loading state on every wait. Long jobs show live
    status, the queue, an estimate and Cancel, survive a closed tab, and cannot be started twice.
30. **The screen updates itself.** After a save the row changes at once and rolls back with a message
    if the save fails. No manual refresh button as a substitute.

### Words

31. **Few, plain words.** Asked many times. A non-technical person reads it once and acts. No
    internal service names, field names, codes or curly-bracket placeholders. Show a country's name,
    not its code.
32. **No em dashes in interface text or generated messages:** the user calls them slop. No names in
    all capitals: called ugly.
33. **One date format across the product:** `dd mm yyyy` unless the product differs, with the team's
    time zone named wherever a time matters.

### Working style

34. **Build it, don't discuss it.** A long design round was cut short for taking too much time. State
    the direction in a few lines and start, unless a plan must be approved first or the step cannot be undone.
35. **Fix the class of problem.** When one screen is corrected, look for the same fault on the other
    screens and fix it in the shared component. The user expects this and will check.
36. **"Remove" and "hide" differ.** Hide means keep the code and take it off the screen. Say which
    one you did.
37. **"Still the same" is the sentence to prevent.** One of the most repeated corrections: work was
    called done without being looked at. Section 6 is not optional.

## 2. Workflow

1. **Look first.** Open the running screen, the nearest finished screen, the shared components and
   the design tokens. Read `PRODUCT.md` or `DESIGN.md` if present. Note the stack and keep it. For
   an empty project use React, TypeScript, Vite, Tailwind and shadcn/ui.
2. **Write five lines and carry on:** who uses it and for what; the one main action; the screen being
   matched; what is on the first screen and what is behind a click; which states exist.
   Marketing pages add: the offer in one plain sentence, a palette and typefaces that fit the subject
   and why, and the one memorable thing.
3. **Check the data.** List each figure and field and the endpoint it comes from. If one has no
   source, build the source or leave the field out. The browser calls the backend API, never the
   database, and holds no secret key.
4. **Build in this order:** structure and data, spacing and alignment, type, colour, states, words,
   motion. Spacing before colour, because colour hides bad layout. Motion last, and only if needed.
5. **Run the checks in section 4** across the whole change, not one corner.
6. **Look at it in a browser** (section 6). Collect every fault, fix them together, look again. Three
   rounds is normally enough.
7. **Remove leftovers:** debug output, unused styles, dead experiments, values that have a token.

Refining keeps the current look, text and behaviour. Redesigning keeps the content and functions and
replaces the look. Do not mix the two, and never redesign by surprise.

## 3. When the source skills disagree (for numbers, use section 4)

| Question | Product screen | Marketing page |
|---|---|---|
| Who decides the look? | The existing product. Skip any step that deals or invents a style. | The brief or reference, then a direction drawn from the subject. |
| Boldness | Precision is the ambition. At most one signature detail. | One bold idea, everything else quiet. |
| Colour | Neutral ramp, one accent, soft status tints as in rule 10. | A committed palette is welcome if the subject supports it. |
| Type | One sans family, fixed sizes. | One or two families, real contrast in size. |
| Card sizes | Same kind, same size. Only a home screen of links may mix sizes by importance. | Vary them so it does not read as a template. |
| Number alignment | Left (rule 7), although craft guides prefer right. | As the design needs. |
| Dialogs | Allowed for the cases in rule 15, although some skills call them a last resort. | Avoid. |
| Hover | Colour or surface step only. | A small lift or image zoom is fine. |
| Page-load motion | None. | One short entrance and at most one or two set pieces. |
| Height | As long as the data needs, paged. | Compose the first screen whole; a small offer can be a single screen with no scroll. |
| Stop for approval of a direction? | No. | Only when replacing an existing brand. |

## 4. Checks

**Layout and spacing**
- Work on a 4px grid for gaps, padding and set heights. Inside a group is tighter than between
  groups. A heading sits closer to its own content than to what comes before it.
- Rows 32 to 40px, one line each. Panels pad 16, cards 16 to 20, page edges 24 to 32.
- One card level. No card inside a card. Inner radius is the outer radius minus the padding.
- Nothing cut off: check the last column, the last tab and open menus. Menus escape containers that
  scroll or clip. Tall dropdowns stop at about 320px and scroll.
- Sticky bars and pinned panels never cover content or trap scrolling.

**Type**
- App sizes: 12, 13 or 14 for data, 16 for section titles, 20 to 24 for the page title. Weights 400,
  500 and 600 only. Prose lines stay under 75 characters.
- Sentence case. `font-variant-numeric: tabular-nums` on figures. One number format per screen.
- Never below 12px on desktop. Inputs are at least 16px on phones, or iOS zooms the page.

**Colour**
- Every colour is a token. Text contrast 4.5:1, large text and control edges 3:1, in each theme used.
- Status is never colour alone; add a word or an icon.
- Good starting tint: `color-mix(in oklab, var(--good) 10%, var(--surface))` with darker text of the
  same hue. If asked for more colour go to 16%, for less go to 6%, rather than adding hues.
- One accent for the main action, the selection and focus. Charts use one leading colour and
  neutrals, unless series must be told apart.

**States: build all of them**
- *Loading:* a skeleton in the shape of the content, no jump when it lands.
- *Empty:* what belongs here, why it is empty, and the button that fills it. "No matches" is a
  different message, with Clear filters.
- *Error:* what failed, whether anything was saved, and Try again. Keep what the user typed.
- *Partial:* one failed section does not blank the page.
- *Long and odd text:* a 60-letter name, one unbroken string, no photo, 0, 1 and 10,000 items.
  Clip with an ellipsis and offer the full text.
- *Controls:* default, hover, focus, pressed, disabled with a reason, busy.
- *People:* hide what a role cannot use; an expired sign-in returns to the same page; when two act at
  once the second is told, and nothing happens twice.

**Motion**
- 120 to 200ms, ease-out, to show what changed. Animate `transform` and `opacity`; name the
  properties, never `transition: all`. Never animate width, height, top or left.
- Nothing loops unless it reports live work. Honour `prefers-reduced-motion`.

**Accessibility**
- Real `button`, `a`, `label`, `table`, `dialog`. Every control has a name; icon buttons need one.
- All of it works by keyboard, in reading order, with a visible focus ring. A dialog or panel takes
  focus, closes on Escape and gives focus back.
- Saved, failed and loading messages reach screen readers through a live region.
- Targets are 24px or more on desktop and 44px on touch.

**Responsive**
- Test 1440, 1024, 768 and 390 wide, and 200% zoom. No sideways page scroll; a wide table scrolls
  inside its own box with the name column pinned.
- On a phone, panels become full screens, filters fold into one button, and the brand name stays on
  one line. Marketing pages always need this view.

**Performance**
- No request chains: start independent requests together, on the server where possible.
- Page, sort and filter on the server. Return only the fields shown. Debounce search by about 250ms
  and drop stale answers.
- Split heavy parts (editors, charts, file viewers) and load them on use. Import from the exact
  module, not a barrel file.
- In React: derive values while rendering instead of in effects, never define a component inside
  another, keep typing state local, give lists stable keys, cache and dedupe requests.
- Size images, reserve their space, load only the font weights used.
- Aim for main content under 2.5s, response to input under 200ms and layout shift under 0.1.
- Told it is slow? Measure, and name the slow request or render, before changing code.

**Words**
- Buttons say the action and the object: "Send email", "Reject 12". The success message uses the same
  verb. Labels have no full stop.
- An error says what happened and what to do next. No blame, no "Oops".
- A change says what it is compared with: "3 fewer than last week".
- Never invent customers, quotes, ratings or figures. On marketing pages the headline names what is
  sold and for whom, so that it could not sit on another company's site.

## 5. Signs of AI-made UI: remove on sight

- Purple to blue gradients, gradient text, coloured glows, blurred blobs, decorative glass.
- A small label or pill above every heading, tracked capitals, 01 / 02 / 03 on things that are not
  steps, one word of a headline in italics or another colour.
- Emoji or sparkles as icons, icons from mixed sets, an arrow after every link.
- Identical cards of icon, title and vague line. A row of big numbers with tiny labels.
- Rounded boxes with a coloured stripe on one edge, one soft shadow under everything, pills everywhere.
- Everything centred and stacked in a narrow column.
- Small sparklines, rings or progress bars that carry no information.
- Fade and slide-up on each section, pulsing dots on things that are not live, cards that grow on
  hover, parallax.
- The usual replacement looks: cream page with a serif and a clay accent, black page with a neon
  accent, newspaper hairlines, monospace labels to look technical. Fine if the brief asks for them.
- "Welcome back" with a wave, exclamation marks, "Search anything...", and words such as seamless,
  unlock, supercharge, elevate, powerful, effortless.
- "Not just X, it's Y", pairs of two-word sentences as headings, stock names, unsourced praise.
- Browser defaults left in a styled page: selection colour, focus ring, date input, scrollbars.

Taking these out is half the job. If the page could then belong to any product, use this product's
own nouns, data and pictures.

**Marketing pages only.** Keep the copy short and the page light on a phone. Left-align body text.
Subtle, moving background detail is liked; heavy scenes that hide the text are not. Animation
libraries are allowed if they earn their size. A video or site given as a reference includes its
motion and scroll behaviour. "Boring and plain" is also a failure, so ship one real visual: the
product itself, a true photograph or a drawn object from its world.

## 6. Prove it in a real browser

Types, lint and unit tests do not show that a screen works. Do this yourself with Playwright or the
browser tool available; do not ask the user to look for you.

1. Start backend and frontend on free ports and confirm they run the current code; an old server is
   a common cause of "still the same". Stop only servers you started.
2. Sign in the normal way and use real data at a realistic volume. Test writes must not reach real
   people or live systems; use a dry run and say so.
3. Open the exact screen the user complained about, at their window size, and compare it with their
   screenshot and with the screen it should match, side by side.
4. Do the whole task by mouse, then by keyboard: sort, filter, open, edit, save, go back, reload.
   Check that the saved value survives a reload.
5. Force the states by intercepting requests: slow, empty, failed, very long text.
6. Take screenshots at the four widths and look at each one. Read the console and network panels: no
   errors, no repeated or chained requests. Time the first load and a second one.
7. Run this in the page and fix or explain every line it returns:

```js
(() => {
  const out = [], seen = {}, vis = e => e.checkVisibility() && e.getClientRects().length;
  const tag = e => `${e.tagName.toLowerCase()} "${(e.innerText || e.value || '').trim().slice(0, 40)}"`;
  const root = document.documentElement;
  if (root.scrollWidth > root.clientWidth) out.push(`page scrolls sideways by ${root.scrollWidth - root.clientWidth}px`);
  for (const e of document.querySelectorAll('body *')) {
    if (!vis(e)) continue;
    const s = getComputedStyle(e), r = e.getBoundingClientRect();
    if (e.scrollWidth > e.clientWidth + 1 && ['hidden', 'clip'].includes(s.overflowX) && !e.title)
      out.push(`cut off, no title: ${tag(e)}`);
    if (e.matches('button, a[href], input, select, textarea, [role=button]')) {
      const name = (!e.matches('input, select, textarea') && e.innerText.trim()) || e.ariaLabel || e.title || e.labels?.length ||
        e.getAttribute('aria-labelledby') || e.querySelector('img[alt]:not([alt=""])') ||
        (e.matches('input[type=submit], input[type=button]') && e.value);
      if (!name) out.push(`no accessible name: ${e.outerHTML.slice(0, 80)}`);
      if (s.display !== 'inline' && (r.width < 24 || r.height < 24)) out.push(`target under 24px: ${tag(e)}`);
      if (e.matches('button') && !e.closest('tr, li, [role=row]') && e.innerText.trim())
        (seen[e.innerText.trim()] ??= []).push(e);
    }
  }
  for (const [t, a] of Object.entries(seen)) if (a.length > 1) out.push(`${a.length} buttons say "${t}"`);
  const text = document.body.innerText;
  if (/\u2014/.test(text)) out.push('em dash in visible text');
  if (/\bundefined\b|\bNaN\b|\[object Object\]|\{\{?\w+\}?\}|lorem ipsum/i.test(text)) out.push('placeholder or broken value in text');
  return out.length ? out : 'clean';
})()
```

8. If it is deployed, check the deployed page too. Pushed is not the same as live.
9. **Leave it running and give the exact link,** with two or three things to click and what they
   should see. Asked for almost every time, so do it unprompted.

Report what you saw, and name any state, width or browser you did not check. If you could not open a
browser, say the screen is unverified; do not call it done.

## 7. When to load a full skill as well

This file covers ordinary work. Load one of these if it is installed, and only one at a time. The
order of authority at the top still applies.

| Load | When |
|---|---|
| `impeccable` | A named deep pass on a product screen: critique, audit, polish, harden, simplify, typeset, or writing a design system file. |
| `design-taste-frontend` (taste-skill) | A full company, product or shop website from nothing. Not for app screens: it picks styles itself and runs its own long finishing gate. |
| `unslop` | An existing screen that looks AI-made and needs a full layer-by-layer cleanup. It stops for approval unless told to go ahead. |
| `frontend-design` | A one-off page that needs an original visual idea and has no brand to follow. |
| `react-best-practices` | Writing or reviewing React or Next.js data loading, bundle size or re-renders in depth. |

---

Credit: ideas adapted and reworded from impeccable (Apache 2.0), taste-skill (MIT), unslop by Damir
Sokolovsky (CC BY 4.0), frontend-design (Apache 2.0) and react-best-practices (MIT). See `THIRD_PARTY.md`.
