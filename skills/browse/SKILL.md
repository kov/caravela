---
name: browse
description: Interactive CDP-controlled browser session for navigating websites, extracting content, and interacting with dynamic pages. Use when you need to explore an unfamiliar site, scrape data, fill forms, or click through JS-heavy UIs.
---

# Skill: caravela browse

caravela drives a Chrome/Chromium browser over the Chrome DevTools Protocol.
Start a session once, then run many commands against it. Works with any
website. The browser can run on a managed Weston RDP display (the default, so
you can watch/interact over RDP), headless, or on your own display.

**Commands shown as `caravela …`.** From a source checkout, use
`cargo run -- …` instead.

---

## Session lifecycle

```bash
caravela session start                 # managed RDP display (default)
caravela session start --headless      # no display needed
caravela session start --system-display  # use the caller's DISPLAY/WAYLAND_DISPLAY
caravela session status                # running? pid/port/profile
caravela session stop                  # kill the session
```

The session persists across commands. With the default (managed) display,
caravela auto-starts a Weston RDP compositor; connect an RDP client to
`127.0.0.1:3389` to watch.

### Lifecycle & sharing — read this

- **Shared and long-lived.** The display and the browser session are shared
  resources. `session start` auto-starts the managed display if needed and is
  **idempotent**: if a session is already running it is *reused*, not replaced
  (you'll see `session already running`). Concurrent `start`s are safe — a file
  lock ensures only one weston/browser is launched.
- **Never auto-stopped.** Nothing is stopped implicitly. The session and the
  display stay up until you explicitly run `session stop` / `display stop`.
  **Don't stop them if another user may be relying on the session** — only stop
  what you started, or when you know you're the sole user.
- **One browser, one profile, one login.** There is a single browser process
  with a single profile, so every command — and every concurrent caller —
  shares the same tab, cookie jar, and login. Two callers driving the browser
  at the same time will collide on the active page. caravela is built for one
  driver at a time (with occasional pile-on); it does not yet isolate
  concurrent users into separate tabs.

---

## Navigation

```bash
caravela navigate <url>     # goto with error detection
caravela url                # print current URL
```

`navigate` prints the final URL, plus an `HTTP <status>` line for HTTP loads
(absent for `data:`/`about:` URLs). It uses `page.goto()` with a 10s timeout
for proper error detection (catches bad URLs, network errors). If the timeout
fires but the page reached `interactive`/`complete` readyState (slow
subresources), it treats that as success; otherwise it falls back to a JS
`window.location.href` assignment with an 8s readyState wait.

---

## Content extraction

```bash
caravela content                   # main-content text (skips nav/footer)
caravela content --full            # full document.body text
caravela content --max-chars 5000
caravela source                    # raw HTML
```

`content` defaults to semantic extraction — it looks for `main`, `article`,
`[role="main"]`, `#content`, `.content`, falling back to `document.body`.
Use `--full` when the page lacks semantic landmarks (most sites outside of
blogs/articles).

---

## Discovery

### links — find what's on the page

```bash
caravela links                         # all links + buttons
caravela links --contains "keyword"    # filter by text or href
caravela links --max 50                # limit results (default 200)
```

Extracts all `<a>` and `<button>` elements with their semantic region
(`nav`, `header`, `main`, `footer`, `aside`, `page`). Output:

```
[nav] Products → https://example.com/products
[main] Sign in → (button)
[footer] Help → /about/help
```

Filtering is case-insensitive on both text and href. Skips empty-text
elements, `href="#"`, and `javascript:` links. Deduplicates by (text, href).

**This is the primary discovery tool for unfamiliar sites.** Use it before
navigating or clicking to find targets.

### find — DOM element search

```bash
caravela find "css-selector" --max 20
```

Returns JSON with tag, text, href, id, class, name, value, type for each
matching element. Useful for inspecting form fields, buttons, etc.

---

## Interaction

```bash
caravela click "css-selector"          # click + wait for settle
caravela type "css-selector" "text"    # fill input field
caravela scroll down 600               # scroll (up|down) [pixels]
```

`click` scrolls the element into view, clicks it, then waits for
`document.readyState` to reach interactive (up to 3s) plus a 300ms settle.

`type` sets the value and dispatches `input` + `change` events. This works
for simple HTML inputs but **not for React/controlled inputs** — see the
eval pattern below.

---

## Waiting

```bash
caravela wait --selector ".results"          # until element appears
caravela wait --load                         # until readyState=complete
caravela wait --selector "#x" --timeout 20000
```

Use after navigation or interaction on JS-heavy pages before extracting.
`--selector` exits non-zero on timeout; `--load` is best-effort.

---

## Screenshots

```bash
caravela screenshot page.png             # current viewport
caravela screenshot page.png --full-page # entire scrollable page
```

Captures PNG. Useful for verifying state or inspecting visual layout.

---

## Cookies / sessions

```bash
caravela cookies export cookies.json   # dump current cookies
caravela cookies import cookies.json   # restore them into the session
caravela cookies persist               # make session cookies durable in place
caravela cookies persist --domain example.com --days 30
```

Use `export`/`import` to move a logged-in session across machines or fresh
sessions: log in once, export, then import later.

Use `persist` to keep a login alive *in the current profile*: it rewrites
in-memory session cookies (which die when the browser closes) as durable
cookies, so the login survives a browser restart. `--domain` limits it to
cookies whose domain contains that substring.

---

## JavaScript evaluation

```bash
caravela eval "document.title"                          # → My Page
caravela eval "document.querySelectorAll('a').length"   # → 42
caravela eval "({foo: 1, bar: 2})"                      # → pretty JSON
```

Strings print without quotes. Objects/arrays print as pretty JSON. Null,
booleans, and numbers print as-is.

### React/controlled input pattern

For inputs managed by React or similar frameworks, `type` won't trigger
state updates. Use the native value setter:

```bash
caravela eval "(function() {
  var input = document.querySelectorAll('input[type=search]')[1];
  input.focus();
  var setter = Object.getOwnPropertyDescriptor(
    window.HTMLInputElement.prototype, 'value').set;
  setter.call(input, 'search term');
  input.dispatchEvent(new Event('input', {bubbles: true}));
  return 'ok';
})()"
```

### Clicking elements by text content

When CSS selectors aren't specific enough, find and click by text:

```bash
caravela eval "(function() {
  var items = document.querySelectorAll('li, button, a, div');
  for (var i = 0; i < items.length; i++) {
    var t = (items[i].textContent || '').trim();
    if (t === 'Exact Button Text') {
      items[i].click();
      return 'clicked';
    }
  }
  return 'not found';
})()"
```

**Shell escaping note:** `!==` gets mangled by bash/fish. Use `>= 0` or
`> -1` instead of `!== -1` for `indexOf` checks.

### Extracting a specific text region

```bash
caravela eval "(function() {
  var text = document.body.innerText;
  var idx = text.indexOf('Section Header');
  if (idx >= 0) return text.substring(idx, idx + 800);
  return 'not found';
})()"
```

---

## Typical workflow

```bash
# 1. Start a session
caravela session start

# 2. Navigate to a site
caravela navigate "https://example.com"

# 3. Discover what's available
caravela links --contains "data"

# 4. Navigate to a target
caravela navigate "https://example.com/data-page"

# 5. Wait for dynamic content, then extract
caravela wait --selector ".report"
caravela content --max-chars 5000

# 6. Interact with dynamic elements
caravela type "input[name=q]" "search query"
caravela click "button[type=submit]"

# 7. Read results
caravela content

# 8. Done
caravela session stop
```

---

## Browser binary

By default caravela uses a system Chrome/Chromium. To pin a reproducible
Chrome-for-Testing build instead, set `browser.mode = "bundled"` in
`~/.config/caravela/config.toml` and run:

```bash
caravela browser install        # download + pin the configured build
caravela browser status         # show mode / build / paths
caravela browser upgrade        # reinstall the configured build
caravela browser rollback       # revert to the previous build
caravela browser reset-profile  # wipe the default profile
```
