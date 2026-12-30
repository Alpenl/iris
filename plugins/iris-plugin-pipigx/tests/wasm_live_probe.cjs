'use strict';
const fs = require('node:fs');
const crypto = require('node:crypto');
const https = require('node:https');

const wasmPath = process.argv[2] || 'target/wasm32-unknown-unknown/release/iris_plugin_pipigx.wasm';
const wasmBytes = fs.readFileSync(wasmPath);
let instance;
let memory;
let nextId = 1000n;
const blobs = new Map();
const streams = new Map();
const pending = [];
const httpSummary = [];

function viewBytes(ptr, len) {
  return Buffer.from(new Uint8Array(memory.buffer, ptr, len));
}
function addBlob(bytes) {
  const id = (++nextId).toString();
  blobs.set(id, Buffer.from(bytes));
  return id;
}
function callEvent(event, label) {
  const input = Buffer.from(JSON.stringify(event), 'utf8');
  const ptr = instance.exports.iris_alloc(input.length);
  new Uint8Array(memory.buffer, ptr, input.length).set(input);
  const packed = BigInt.asUintN(64, instance.exports.iris_on_event(ptr, input.length));
  const outPtr = Number(packed >> 32n);
  const outLen = Number(packed & 0xffff_ffffn);
  let output = Buffer.alloc(0);
  if (outPtr && outLen) output = Buffer.from(viewBytes(outPtr, outLen));
  if (outPtr && outLen) instance.exports.iris_dealloc(outPtr, outLen);
  instance.exports.iris_dealloc(ptr, input.length);
  if (!output.length) throw new Error(label + ': empty Wasm callback reply');
  const reply = JSON.parse(output.toString('utf8'));
  if (reply.error) throw new Error(label + ': ABI error ' + JSON.stringify(reply.error));
  if (!reply || !Array.isArray(reply.ok)) throw new Error(label + ': malformed ABI reply');
  return reply.ok;
}

const generation = { media: '0', seek: '0', context: '0' };
const windowEvent = body => ({ event: 'window', window: '42', generation, body });
const imports = {
  iris_v2: {
    host_blob_new(ptr, len) { return BigInt(addBlob(viewBytes(ptr, len))); },
    host_blob_len(handle) {
      const blob = blobs.get(BigInt(handle).toString());
      return blob ? BigInt(blob.length) : -7n;
    },
    host_blob_read(handle, offset, dst, cap) {
      const blob = blobs.get(BigInt(handle).toString());
      if (!blob) return -7n;
      const start = Number(offset);
      const size = Math.min(Number(cap), Math.max(0, blob.length - start));
      new Uint8Array(memory.buffer, dst, size).set(blob.subarray(start, start + size));
      return BigInt(size);
    },
    host_clock(kind) { return kind === 0 ? BigInt(Date.now()) : 123456n; },
    host_close(handle) {
      const id = BigInt(handle).toString();
      blobs.delete(id);
      streams.delete(id);
      return 0;
    },
    host_random(dst, len) {
      crypto.randomFillSync(new Uint8Array(memory.buffer, dst, len));
      return 0;
    },
    host_submit(ptr, len) {
      const task = JSON.parse(viewBytes(ptr, len).toString('utf8'));
      const id = (++nextId).toString();
      const requestBody = task.body_handle == null
        ? null
        : Buffer.from(blobs.get(String(task.body_handle)) || []);
      pending.push({ id, task, requestBody });
      return BigInt(id);
    },
  },
};

function pairsToObject(pairs) {
  const headers = {};
  for (const pair of pairs || []) {
    if (Array.isArray(pair) && pair.length >= 2) headers[String(pair[0])] = String(pair[1]);
  }
  return headers;
}
function requestHttps(task, body) {
  return new Promise((resolve, reject) => {
    const url = new URL(task.url);
    const headers = pairsToObject(task.headers);
    if (body && !Object.keys(headers).some(name => name.toLowerCase() === 'content-length')) {
      headers['Content-Length'] = String(body.length);
    }
    const req = https.request({
      hostname: url.hostname,
      port: url.port || 443,
      path: url.pathname + url.search,
      method: task.method || 'GET',
      headers,
      timeout: Number(task.timeout_ms || 30000),
    }, response => {
      const chunks = [];
      response.on('data', chunk => chunks.push(Buffer.from(chunk)));
      response.on('end', () => {
        const headerPairs = [];
        for (let i = 0; i < response.rawHeaders.length; i += 2) {
          headerPairs.push([response.rawHeaders[i], response.rawHeaders[i + 1]]);
        }
        resolve({
          status: response.statusCode || 0,
          url: task.url,
          headers: headerPairs,
          body: Buffer.concat(chunks),
        });
      });
    });
    req.on('timeout', () => req.destroy(new Error('request timed out')));
    req.on('error', reject);
    if (body && body.length) req.write(body);
    req.end();
  });
}
function header(pairs, wanted) {
  const pair = (pairs || []).find(([name]) => String(name).toLowerCase() === wanted.toLowerCase());
  return pair ? String(pair[1]) : '';
}
function showCommands(commands, phase) {
  for (const command of commands) {
    if (command.command === 'source_error') {
      console.log('PLUGIN_SOURCE_ERROR phase=' + phase + ' message=' + command.message);
      httpSummary.push({ phase, sourceError: command.message });
    } else if (command.command === 'provide_source_page') {
      const entries = command.page.entries || [];
      const videos = entries.filter(entry => entry.kind === 'video').length;
      const photos = entries.filter(entry => entry.kind === 'photo').length;
      console.log('PLUGIN_SOURCE_PAGE phase=' + phase + ' entries=' + entries.length + ' videos=' + videos + ' photos=' + photos);
      httpSummary.push({ phase, pageEntries: entries.length, videos, photos });
    }
  }
}
async function processTask(row) {
  const task = row.task;
  if (task.operation === 'http_start') {
    const path = new URL(task.url).pathname;
    const response = await requestHttps(task, row.requestBody);
    const contentType = header(response.headers, 'content-type');
    const protocol = header(response.headers, 'x-xc-proto-res');
    const summary = {
      path,
      status: response.status,
      contentType,
      protocolHeaderPresent: Boolean(protocol),
      protocolHeaderLength: protocol.length,
      bodyBytes: response.body.length,
      ivByte1: response.body.length > 1 ? response.body[1] : null,
    };
    console.log('LIVE_HTTP_RESPONSE ' + JSON.stringify(summary));
    const streamHandle = (++nextId).toString();
    streams.set(streamHandle, { body: response.body, offset: 0 });
    const commands = callEvent(windowEvent({
      event: 'completed',
      operation_id: row.id,
      generation,
      result: { ok: {
        state: 'response',
        stream_handle: streamHandle,
        status: response.status,
        url: response.url,
        headers: response.headers,
        written: null,
      } },
    }), 'HttpStartCompleted');
    showCommands(commands, path);
    return;
  }
  if (task.operation === 'http_read') {
    const streamHandle = String(task.handle);
    const stream = streams.get(streamHandle);
    if (!stream) throw new Error('missing HTTP stream handle ' + streamHandle);
    const limit = Number(task.len || 262144);
    const chunk = stream.body.subarray(stream.offset, Math.min(stream.offset + limit, stream.body.length));
    stream.offset += chunk.length;
    const eof = chunk.length === 0;
    const blob = addBlob(chunk);
    if (eof) streams.delete(streamHandle);
    const commands = callEvent(windowEvent({
      event: 'completed',
      operation_id: row.id,
      generation,
      result: { ok: { eof, text: false, blob } },
    }), 'HttpReadCompleted');
    showCommands(commands, 'HttpRead');
    return;
  }
  throw new Error('unsupported host task operation: ' + task.operation);
}

async function main() {
  ({ instance } = await WebAssembly.instantiate(wasmBytes, imports));
  memory = instance.exports.memory;
  if (instance.exports.iris_abi_version() !== 2) throw new Error('unexpected Iris ABI version');
  showCommands(callEvent({
    event: 'init', protocol: 2, abi: 2, api_version: '0.0.9', host_version: '0.0.67',
    role: 'control', generation, capabilities: ['media_source', 'url_resolver', 'net_http'], snapshot: null,
  }, 'Init'), 'Init');
  showCommands(callEvent(windowEvent({
    event: 'source_browse', request_id: '100', source_id: 'recommend',
    folder_id: null, page: null, query: null, filters: {},
  }), 'SourceBrowse'), 'SourceBrowse');

  let count = 0;
  while (pending.length && count < 20) {
    await processTask(pending.shift());
    count++;
  }
  if (pending.length) throw new Error('live probe task limit exceeded; remaining=' + pending.length);
  console.log('LIVE_WASM_PROBE_SUMMARY ' + JSON.stringify({ tasks: count, http: httpSummary }));
  if (httpSummary.some(item => item.sourceError && String(item.sourceError).includes('AuthFailed'))) {
    process.exitCode = 2;
  }
}
main().catch(error => {
  console.error('LIVE_WASM_PROBE_FATAL ' + (error && error.stack ? error.stack : String(error)));
  process.exitCode = 1;
});
