// Read-only DAV collection. The host resolves the reviewed endpoint and
// attaches credentials. No URL, raw response or file handle crosses this API.
export function browse(request) {
    if (request.phase === "request") {
        return {
            method: "PROPFIND",
            depth: 1,
            properties: ["displayname", "resourcetype", "getcontentlength", "getetag"]
        };
    }

    // Keep all entries, including resources with no known viewer. Folder and
    // file handles stay opaque and stable within the host's page.
    const folders = [];
    const files = [];
    for (const entry of request.entries) {
        if (entry.collection) folders.push(entry.id);
        else files.push(entry.id);
    }
    return { entries: folders.concat(files) };
}
