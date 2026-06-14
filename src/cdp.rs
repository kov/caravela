//! Low-level CDP helpers: connect to a running session, evaluate JS, and a few
//! text utilities shared by the high-level [`crate::actions`].

use std::future::Future;
use std::time::Duration;

use chromiumoxide::{Browser, Page};
use futures_util::StreamExt;

/// Connect to a running browser over CDP, hand the [`Browser`] and active
/// [`Page`] to `f`, then disconnect.
///
/// The `Browser` is moved into the caller's future, so it stays alive for the
/// duration of the closure — keep it for browser-scoped operations (cookies),
/// or ignore it and use [`with_page`].
pub fn with_browser<F, Fut, T>(port: u16, f: F) -> Result<T, String>
where
    F: FnOnce(Browser, Page) -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
        .map_err(|err| format!("failed to create tokio runtime: {err}"))?;

    runtime.block_on(async {
        let url = format!("http://127.0.0.1:{port}");
        let (browser, mut handler) = Browser::connect(&url)
            .await
            .map_err(|err| format!("failed to connect to browser at {url}: {err}"))?;

        let handler_task = tokio::spawn(async move {
            while let Some(next) = handler.next().await {
                if next.is_err() {
                    break;
                }
            }
        });

        // The handler needs a moment to discover existing targets after connect.
        let mut page = None;
        for _ in 0..20 {
            if let Ok(pages) = browser.pages().await
                && let Some(p) = pages.into_iter().next()
            {
                page = Some(p);
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let page = page.ok_or_else(|| "no pages found in browser".to_string())?;

        let result = f(browser, page).await;
        handler_task.abort();
        result
    })
}

/// Like [`with_browser`], but only exposes the active [`Page`].
pub fn with_page<F, Fut, T>(port: u16, f: F) -> Result<T, String>
where
    F: FnOnce(Page) -> Fut,
    Fut: Future<Output = Result<T, String>>,
{
    with_browser(port, move |browser, page| async move {
        let _keep_alive = browser;
        f(page).await
    })
}

/// Evaluate a JS expression on a page, returning the JSON value.
pub async fn eval_on_page(page: &Page, js: &str) -> Result<serde_json::Value, String> {
    let result = page
        .evaluate(js.to_string())
        .await
        .map_err(|err| format!("JS evaluation failed: {err}"))?;
    Ok(result.into_value().unwrap_or(serde_json::Value::Null))
}

/// Poll `document.readyState` until it reaches `target` (or beyond) or timeout.
/// State ordering: loading < interactive < complete. Best-effort: returns Ok
/// even on timeout.
pub async fn wait_for_ready_state(
    page: &Page,
    target: &str,
    timeout_ms: u64,
) -> Result<(), String> {
    let target_rank = ready_rank(target);
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        let value = eval_on_page(page, "document.readyState").await?;
        if ready_rank(value.as_str().unwrap_or("loading")) >= target_rank {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

fn ready_rank(state: &str) -> u8 {
    match state {
        "complete" => 2,
        "interactive" => 1,
        _ => 0,
    }
}

/// Poll until an element matching `selector` exists, or timeout. Returns true
/// if the element appeared.
pub async fn wait_for_selector(
    page: &Page,
    selector: &str,
    timeout_ms: u64,
) -> Result<bool, String> {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    let js = format!("!!document.querySelector({sel_json})");
    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        if eval_on_page(page, &js).await?.as_bool().unwrap_or(false) {
            return Ok(true);
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// Collapse runs of blank lines into a single blank line.
pub fn collapse_blank_lines(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut prev_blank = false;
    for line in text.lines() {
        if line.trim().is_empty() {
            if !prev_blank {
                result.push('\n');
                prev_blank = true;
            }
        } else {
            result.push_str(line);
            result.push('\n');
            prev_blank = false;
        }
    }
    result
}

/// Build JS that returns attributes of elements matching `selector`.
pub fn find_elements_js(selector: &str, max_results: usize) -> String {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(function() {{
            var els = document.querySelectorAll({sel_json});
            var results = [];
            var limit = {max_results};
            for (var i = 0; i < els.length && results.length < limit; i++) {{
                var el = els[i];
                results.push({{
                    tag: el.tagName.toLowerCase(),
                    text: (el.textContent || '').trim().substring(0, 200),
                    href: el.getAttribute('href') || '',
                    id: el.id || '',
                    class: el.className || '',
                    name: el.getAttribute('name') || '',
                    value: el.value || '',
                    type: el.getAttribute('type') || ''
                }});
            }}
            return results;
        }})()"#
    )
}

/// Truncate a string to at most `max` Unicode characters.
pub fn truncate_str(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_blank_lines_collapses_runs() {
        // Runs of blank lines collapse to a single blank line, not zero.
        let input = "a\n\n\n\nb\n\nc\n";
        assert_eq!(collapse_blank_lines(input), "a\n\nb\n\nc\n");
    }

    #[test]
    fn truncate_str_respects_char_boundaries() {
        assert_eq!(truncate_str("héllo", 3), "hél");
        assert_eq!(truncate_str("hi", 10), "hi");
    }

    #[test]
    fn ready_rank_orders_states() {
        assert!(ready_rank("complete") > ready_rank("interactive"));
        assert!(ready_rank("interactive") > ready_rank("loading"));
        assert_eq!(ready_rank("garbage"), 0);
    }

    #[test]
    fn find_elements_js_embeds_selector_and_limit() {
        let js = find_elements_js("a.link", 5);
        assert!(js.contains("\"a.link\""));
        assert!(js.contains("var limit = 5"));
    }
}
