//! Paginated UTF-8 text and Markdown candidate viewer using API 0.0.10.
//! Each invocation operates strictly on the selected resource blob supplied by
//! the host; no file paths, credentials or persistent guest state are retained.
use iris_plugin_sdk::{
    api::{
        v2::{ErrorCode, WireU64},
        validate_text,
    },
    viewer::{ViewerInput, ViewerResult},
};

const MAX_DOC_BYTES: u64 = 256 * 1024;
const PAGE_LINES: usize = 20;
const MAX_PAGE_BYTES: usize = 16 * 1024;

fn paginate(content: &str) -> Result<Vec<String>, ErrorCode> {
    let mut pages = Vec::new();
    let mut current = String::new();
    let mut line_count = 0usize;

    for raw_line in content.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.len() > MAX_PAGE_BYTES {
            return Err(ErrorCode::Unsupported);
        }
        let added = line.len() + usize::from(!current.is_empty());
        if !current.is_empty() && (line_count >= PAGE_LINES || current.len() + added > MAX_PAGE_BYTES)
        {
            if !current.trim().is_empty() {
                validate_text(&current, 32 * 1024).map_err(|_| ErrorCode::InvalidArgument)?;
                pages.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            line_count = 0;
        }
        if !current.is_empty() {
            current.push('\n');
        }
        current.push_str(line);
        line_count += 1;
    }
    if !current.trim().is_empty() {
        validate_text(&current, 32 * 1024).map_err(|_| ErrorCode::InvalidArgument)?;
        pages.push(current);
    }
    if pages.is_empty() {
        return Err(ErrorCode::Unsupported);
    }
    Ok(pages)
}

fn parse_locator(locator: Option<&str>, total: usize) -> Result<usize, ErrorCode> {
    let Some(key) = locator else {
        return Ok(1);
    };
    let rest = key.strip_prefix("page-").ok_or(ErrorCode::Unsupported)?;
    if rest.is_empty()
        || rest.starts_with('0')
        || !rest.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(ErrorCode::Unsupported);
    }
    let page: usize = rest.parse().map_err(|_| ErrorCode::Unsupported)?;
    if !(1..=total).contains(&page) {
        return Err(ErrorCode::Unsupported);
    }
    Ok(page)
}

/// Render one page of a selected plain-text/Markdown resource.
pub fn render(input: &ViewerInput, bytes: &[u8]) -> Result<ViewerResult, ErrorCode> {
    if input.size.0 == 0 || input.size.0 > MAX_DOC_BYTES {
        return Err(ErrorCode::Unsupported);
    }
    if input.offset.0 == 0 && (bytes.len() as u64) < input.size.0 {
        return Ok(ViewerResult::Read {
            offset: WireU64(0),
            len: input.size.0 as u32,
        });
    }
    if input.offset.0 != 0 || (bytes.len() as u64) != input.size.0 {
        return Err(ErrorCode::Unsupported);
    }
    let content = std::str::from_utf8(bytes).map_err(|_| ErrorCode::InvalidArgument)?;
    let pages = paginate(content)?;
    let page = parse_locator(input.locator.as_deref(), pages.len())?;
    let previous = (page > 1).then(|| format!("page-{}", page - 1));
    let next = (page < pages.len()).then(|| format!("page-{}", page + 1));
    Ok(ViewerResult::Display {
        title: "文档查看器".into(),
        text: pages[page - 1].clone(),
        locator: format!("page-{page}"),
        previous,
        next,
    })
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use iris_plugin_sdk::{
        api::v2::{ErrorCode, HostCommand, HostEvent},
        client::WasmHost,
        serde_json::Value,
        viewer,
    };

    fn handle(event: HostEvent<Value>) -> Result<Vec<HostCommand>, ErrorCode> {
        viewer::dispatch(&mut WasmHost, event, super::render)
    }

    iris_plugin_sdk::export_typed_plugin!(handle);
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;
