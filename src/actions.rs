//! High-level browse actions, each attaching to the running session over CDP.
//!
//! Functions return structured data rather than printing, so both the CLI and
//! library embedders can use them. The CLI is responsible for formatting.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chromiumoxide::cdp::browser_protocol::network::{Cookie, CookieParam, TimeSinceEpoch};
use chromiumoxide::page::ScreenshotParams;
use serde::{Deserialize, Serialize};

use crate::cdp::{
    collapse_blank_lines, eval_on_page, find_elements_js, truncate_str, wait_for_ready_state,
    wait_for_selector, with_browser, with_page,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollDirection {
    Up,
    Down,
}

impl ScrollDirection {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "up" => Ok(Self::Up),
            "down" => Ok(Self::Down),
            _ => Err(format!("invalid scroll direction: {s} (use up or down)")),
        }
    }

    pub fn dy(self, pixels: u32) -> i64 {
        match self {
            Self::Up => -(pixels as i64),
            Self::Down => pixels as i64,
        }
    }
}

/// Page text returned by [`content`].
#[derive(Debug, Clone)]
pub struct PageContent {
    pub text: String,
    pub truncated: bool,
    pub max_chars: usize,
}

/// A link or button discovered by [`links`].
#[derive(Debug, Clone)]
pub struct Link {
    pub region: String,
    pub text: String,
    pub href: String,
}

/// Result of a [`navigate`] call.
#[derive(Debug, Clone)]
pub struct NavResult {
    /// The final URL after any redirects.
    pub url: String,
    /// HTTP status of the main navigation response, when one was observed.
    /// `None` for non-HTTP loads (e.g. `data:`/`about:`) or when the
    /// timeout-fallback path was taken.
    pub status: Option<u16>,
}

/// Navigate to `url`, returning the final URL and main-response HTTP status.
pub fn navigate(port: u16, url: &str) -> Result<NavResult, String> {
    let url = url.to_string();
    with_page(port, |page| async move {
        // page.goto() first for proper error detection (bad URLs, network
        // errors); fall back to JS assignment if it times out on slow
        // subresources but the document already reached interactive/complete.
        let goto = tokio::time::timeout(Duration::from_secs(10), async {
            page.goto(&url)
                .await
                .map_err(|err| format!("navigation to {url} failed: {err}"))?;
            Ok::<_, String>(page.wait_for_navigation_response().await.ok().flatten())
        })
        .await;

        let mut status = None;
        match goto {
            Ok(Ok(response)) => {
                status = response
                    .and_then(|req| req.response.as_ref().map(|resp| resp.status))
                    .and_then(|code| u16::try_from(code).ok());
            }
            Ok(Err(err)) => return Err(err),
            Err(_timeout) => {
                let state = eval_on_page(&page, "document.readyState").await?;
                let ready = state.as_str().unwrap_or("loading");
                if ready != "interactive" && ready != "complete" {
                    let url_json =
                        serde_json::to_string(&url).unwrap_or_else(|_| "\"\"".to_string());
                    eval_on_page(&page, &format!("window.location.href = {url_json}")).await?;
                    wait_for_ready_state(&page, "interactive", 8000).await?;
                }
            }
        }

        let value = eval_on_page(&page, "window.location.href").await?;
        Ok(NavResult {
            url: value.as_str().unwrap_or(&url).to_string(),
            status,
        })
    })
}

/// Extract page text. With `full`, returns `document.body`; otherwise the main
/// content region (`main`, `article`, `[role=main]`, `#content`, `.content`).
pub fn content(port: u16, max_chars: usize, full: bool) -> Result<PageContent, String> {
    with_page(port, |page| async move {
        let js = if full {
            "document.body.innerText"
        } else {
            "(document.querySelector('main, article, [role=\"main\"], #content, .content') || document.body).innerText"
        };
        let value = eval_on_page(&page, js).await?;
        let cleaned = collapse_blank_lines(value.as_str().unwrap_or(""));
        if cleaned.chars().count() > max_chars {
            Ok(PageContent {
                text: truncate_str(&cleaned, max_chars).to_string(),
                truncated: true,
                max_chars,
            })
        } else {
            Ok(PageContent {
                text: cleaned,
                truncated: false,
                max_chars,
            })
        }
    })
}

/// Raw HTML of the current document.
pub fn source(port: u16) -> Result<String, String> {
    with_page(port, |page| async move {
        let value = eval_on_page(&page, "document.documentElement.outerHTML").await?;
        Ok(value.as_str().unwrap_or("").to_string())
    })
}

/// The current page URL.
pub fn current_url(port: u16) -> Result<String, String> {
    with_page(port, |page| async move {
        let value = eval_on_page(&page, "window.location.href").await?;
        Ok(value.as_str().unwrap_or("").to_string())
    })
}

/// Click the first element matching `selector`, then wait for the page to
/// settle.
pub fn click(port: u16, selector: &str) -> Result<(), String> {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    let js = format!(
        r#"(function() {{
            var el = document.querySelector({sel_json});
            if (!el) throw new Error('element not found: ' + {sel_json});
            el.scrollIntoView({{block: 'center'}});
            el.click();
            return 'ok';
        }})()"#
    );
    with_page(port, |page| async move {
        eval_on_page(&page, &js).await?;
        wait_for_ready_state(&page, "interactive", 3000).await?;
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ok(())
    })
}

/// Set the value of an input and dispatch `input` + `change` events.
pub fn type_text(port: u16, selector: &str, text: &str) -> Result<(), String> {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    let text_json = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string());
    let js = format!(
        r#"(function() {{
            var el = document.querySelector({sel_json});
            if (!el) throw new Error('element not found: ' + {sel_json});
            el.focus();
            el.value = {text_json};
            el.dispatchEvent(new Event('input', {{bubbles: true}}));
            el.dispatchEvent(new Event('change', {{bubbles: true}}));
            return 'ok';
        }})()"#
    );
    with_page(port, |page| async move {
        eval_on_page(&page, &js).await?;
        Ok(())
    })
}

/// Find elements matching `selector`, returning a JSON array of their
/// attributes (tag, text, href, id, class, name, value, type).
pub fn find(port: u16, selector: &str, max_results: usize) -> Result<serde_json::Value, String> {
    let js = find_elements_js(selector, max_results);
    with_page(port, |page| async move { eval_on_page(&page, &js).await })
}

/// Whether any element matches `selector`.
pub fn exists(port: u16, selector: &str) -> Result<bool, String> {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    let js = format!("!!document.querySelector({sel_json})");
    with_page(port, |page| async move {
        Ok(eval_on_page(&page, &js).await?.as_bool().unwrap_or(false))
    })
}

/// Evaluate a JS expression and return the raw JSON value — for embedders that
/// want structured results rather than the formatted string from [`eval`].
pub fn eval_value(port: u16, expression: &str) -> Result<serde_json::Value, String> {
    let expression = expression.to_string();
    with_page(port, |page| async move {
        eval_on_page(&page, &expression).await
    })
}

/// Scroll the page up or down by `pixels`.
pub fn scroll(port: u16, direction: ScrollDirection, pixels: u32) -> Result<(), String> {
    let js = format!("window.scrollBy(0, {})", direction.dy(pixels));
    with_page(port, |page| async move {
        eval_on_page(&page, &js).await?;
        Ok(())
    })
}

/// Evaluate a raw JS expression, returning a formatted scalar/JSON string.
pub fn eval(port: u16, expression: &str) -> Result<String, String> {
    let expression = expression.to_string();
    with_page(port, |page| async move {
        let value = eval_on_page(&page, &expression).await?;
        Ok(match value {
            serde_json::Value::String(s) => s,
            serde_json::Value::Null => "null".to_string(),
            serde_json::Value::Bool(b) => b.to_string(),
            serde_json::Value::Number(n) => n.to_string(),
            other => serde_json::to_string_pretty(&other).unwrap_or_else(|_| other.to_string()),
        })
    })
}

/// Discover links and buttons on the page, tagged by semantic region.
pub fn links(port: u16, contains: Option<&str>, max_results: usize) -> Result<Vec<Link>, String> {
    let contains = contains.map(|s| s.to_lowercase());
    with_page(port, |page| async move {
        let js = r#"(function() {
            var seen = {};
            var results = [];
            var regions = 'nav, header, main, footer, aside, [role=navigation], [role=main], [role=banner], [role=contentinfo]';

            function getRegion(el) {
                var node = el;
                while (node && node !== document.body) {
                    if (node.matches && node.matches(regions)) {
                        var tag = node.tagName.toLowerCase();
                        var role = node.getAttribute('role') || '';
                        if (role === 'navigation' || tag === 'nav') return 'nav';
                        if (role === 'banner' || tag === 'header') return 'header';
                        if (role === 'main' || tag === 'main') return 'main';
                        if (role === 'contentinfo' || tag === 'footer') return 'footer';
                        if (tag === 'aside') return 'aside';
                        return tag;
                    }
                    node = node.parentElement;
                }
                return 'page';
            }

            var anchors = document.querySelectorAll('a[href]');
            for (var i = 0; i < anchors.length; i++) {
                var a = anchors[i];
                var text = (a.textContent || '').trim().substring(0, 80);
                if (!text) continue;
                var href = a.getAttribute('href') || '';
                if (href === '#' || href.indexOf('javascript:') === 0) continue;
                var key = text + '\t' + href;
                if (seen[key]) continue;
                seen[key] = true;
                results.push({text: text, href: href, region: getRegion(a)});
            }

            var buttons = document.querySelectorAll('button');
            for (var j = 0; j < buttons.length; j++) {
                var btn = buttons[j];
                var btxt = (btn.textContent || '').trim().substring(0, 80);
                if (!btxt) continue;
                var bkey = btxt + '\t(button)';
                if (seen[bkey]) continue;
                seen[bkey] = true;
                results.push({text: btxt, href: '(button)', region: getRegion(btn)});
            }

            return results;
        })()"#;

        let value = eval_on_page(&page, js).await?;
        let entries = value.as_array().ok_or("unexpected JS result for links")?;

        let mut out = Vec::new();
        for entry in entries {
            if out.len() >= max_results {
                break;
            }
            let text = entry["text"].as_str().unwrap_or("");
            let href = entry["href"].as_str().unwrap_or("");
            let region = entry["region"].as_str().unwrap_or("page");

            if let Some(ref filter) = contains
                && !text.to_lowercase().contains(filter.as_str())
                && !href.to_lowercase().contains(filter.as_str())
            {
                continue;
            }

            out.push(Link {
                region: region.to_string(),
                text: text.to_string(),
                href: href.to_string(),
            });
        }
        Ok(out)
    })
}

/// Capture a screenshot of the current page to `path` (PNG).
pub fn screenshot(port: u16, path: &Path, full_page: bool) -> Result<(), String> {
    let path = path.to_path_buf();
    with_page(port, |page| async move {
        let params = ScreenshotParams::builder().full_page(full_page).build();
        page.save_screenshot(params, &path)
            .await
            .map_err(|err| format!("failed to capture screenshot to {}: {err}", path.display()))?;
        Ok(())
    })
}

/// Wait until an element matching `selector` appears. Returns true if it did.
pub fn wait_selector(port: u16, selector: &str, timeout_ms: u64) -> Result<bool, String> {
    let selector = selector.to_string();
    with_page(port, |page| async move {
        wait_for_selector(&page, &selector, timeout_ms).await
    })
}

/// Wait until `document.readyState` reaches `complete` (or timeout).
pub fn wait_load(port: u16, timeout_ms: u64) -> Result<(), String> {
    with_page(port, |page| async move {
        wait_for_ready_state(&page, "complete", timeout_ms).await
    })
}

/// JSON-serialisable cookie record, written by [`cookies_export`] and read by
/// [`cookies_import`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub http_only: bool,
    /// Expiry as seconds since the Unix epoch; `None` for session cookies.
    #[serde(default)]
    pub expires: Option<f64>,
}

/// Export the session's cookies to `path` as JSON. Returns the count written.
pub fn cookies_export(port: u16, path: &Path) -> Result<usize, String> {
    let path = path.to_path_buf();
    with_browser(port, |browser, _page| async move {
        let cookies = browser
            .get_cookies()
            .await
            .map_err(|err| format!("failed to read cookies: {err}"))?;
        let stored: Vec<StoredCookie> = cookies.iter().map(stored_from_cookie).collect();
        let json = serde_json::to_string_pretty(&stored)
            .map_err(|err| format!("failed to serialise cookies: {err}"))?;
        std::fs::write(&path, json)
            .map_err(|err| format!("failed to write {}: {err}", path.display()))?;
        Ok(stored.len())
    })
}

/// Import cookies from a JSON file into the session. Returns the count set.
pub fn cookies_import(port: u16, path: &Path) -> Result<usize, String> {
    let path = path.to_path_buf();
    let json = std::fs::read_to_string(&path)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    let stored: Vec<StoredCookie> = serde_json::from_str(&json)
        .map_err(|err| format!("failed to parse {}: {err}", path.display()))?;

    with_browser(port, |browser, _page| async move {
        let params: Vec<CookieParam> = stored.iter().map(param_from_stored).collect();
        let count = params.len();
        browser
            .set_cookies(params)
            .await
            .map_err(|err| format!("failed to set cookies: {err}"))?;
        Ok(count)
    })
}

/// Convert matching in-memory session cookies into durable ones so a login
/// survives browser restarts. When `domain_filter` is given, only cookies whose
/// domain contains that substring are affected. Returns the count persisted.
pub fn cookies_persist(
    port: u16,
    domain_filter: Option<&str>,
    ttl_days: f64,
) -> Result<usize, String> {
    let domain_filter = domain_filter.map(str::to_string);
    with_browser(port, |browser, _page| async move {
        let cookies = browser
            .get_cookies()
            .await
            .map_err(|err| format!("failed to read cookies: {err}"))?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "system time is before the unix epoch".to_string())?
            .as_secs_f64();
        let expires = now + ttl_days * 86_400.0;

        let mut params = Vec::new();
        for c in &cookies {
            if !c.session {
                continue;
            }
            if let Some(filter) = domain_filter.as_deref()
                && !c.domain.contains(filter)
            {
                continue;
            }
            let mut builder = CookieParam::builder()
                .name(&c.name)
                .value(&c.value)
                .domain(&c.domain)
                .path(&c.path)
                .secure(c.secure)
                .http_only(c.http_only)
                .expires(TimeSinceEpoch::new(expires));
            if let Some(same_site) = c.same_site.clone() {
                builder = builder.same_site(same_site);
            }
            params.push(
                builder
                    .build()
                    .map_err(|err| format!("failed to build cookie param: {err}"))?,
            );
        }

        let count = params.len();
        if count > 0 {
            browser
                .set_cookies(params)
                .await
                .map_err(|err| format!("failed to set cookies: {err}"))?;
        }
        Ok(count)
    })
}

fn stored_from_cookie(c: &Cookie) -> StoredCookie {
    StoredCookie {
        name: c.name.clone(),
        value: c.value.clone(),
        domain: c.domain.clone(),
        path: c.path.clone(),
        secure: c.secure,
        http_only: c.http_only,
        // CDP reports -1 for session cookies.
        expires: if c.session || c.expires < 0.0 {
            None
        } else {
            Some(c.expires)
        },
    }
}

fn param_from_stored(c: &StoredCookie) -> CookieParam {
    let mut builder = CookieParam::builder()
        .name(&c.name)
        .value(&c.value)
        .domain(&c.domain)
        .path(&c.path)
        .secure(c.secure)
        .http_only(c.http_only);
    if let Some(expires) = c.expires {
        builder = builder.expires(TimeSinceEpoch::new(expires));
    }
    builder
        .build()
        .expect("cookie param requires name and value, both present")
}
