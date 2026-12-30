'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const crypto = require('node:crypto');

const wasmPath = process.argv[2] || 'target/wasm32-unknown-unknown/release/iris_plugin_pipigx.wasm';
const wasmBytes = fs.readFileSync(wasmPath);
let instance;
let memory;
let nextId = 1000n;
const blobs = new Map();
const submittedTasks = [];

function viewBytes(ptr, len) {
  return Buffer.from(new Uint8Array(memory.buffer, ptr, len));
}
function addBlob(bytes) {
  const id = (++nextId).toString();
  blobs.set(id, Buffer.from(bytes));
  return id;
}

const imports = {
  iris_v2: {
    host_blob_new(ptr, len) {
      const id = addBlob(viewBytes(ptr, len));
      return BigInt(id);
    },
    host_blob_len(handle) {
      const data = blobs.get(BigInt(handle).toString());
      return data ? BigInt(data.length) : -7n;
    },
    host_blob_read(handle, offset, dst, cap) {
      const data = blobs.get(BigInt(handle).toString());
      if (!data) return -7n;
      const start = Number(offset);
      const count = Math.min(Number(cap), Math.max(0, data.length - start));
      new Uint8Array(memory.buffer, dst, count).set(data.subarray(start, start + count));
      return BigInt(count);
    },
    host_clock(kind) {
      // Iris ABI kind=0 is Unix milliseconds; kind=1 is monotonic milliseconds.
      return kind === 0 ? 1_798_500_000_000n : 123_456n;
    },
    host_close(handle) {
      blobs.delete(BigInt(handle).toString());
      return 0;
    },
    host_random(dst, len) {
      crypto.randomFillSync(new Uint8Array(memory.buffer, dst, len));
      return 0;
    },
    host_submit(ptr, len) {
      const task = JSON.parse(viewBytes(ptr, len).toString('utf8'));
      const id = (++nextId).toString();
      submittedTasks.push({ id, task });
      return BigInt(id);
    },
  },
};

function callEvent(event, label) {
  const input = Buffer.from(JSON.stringify(event), 'utf8');
  const inputPtr = instance.exports.iris_alloc(input.length);
  new Uint8Array(memory.buffer, inputPtr, input.length).set(input);
  const packed = instance.exports.iris_on_event(inputPtr, input.length);
  const packedU64 = BigInt.asUintN(64, packed);
  const outputPtr = Number((packedU64 >> 32n) & 0xffff_ffffn);
  const outputLen = Number(packedU64 & 0xffff_ffffn);
  let output = Buffer.alloc(0);
  if (outputPtr !== 0 && outputLen !== 0) {
    output = Buffer.from(viewBytes(outputPtr, outputLen));
  }
  if (outputPtr !== 0 && outputLen !== 0) {
    instance.exports.iris_dealloc(outputPtr, outputLen);
  }
  instance.exports.iris_dealloc(inputPtr, input.length);
  assert.ok(output.length > 0, label + ': callback returned no ABI reply');
  const reply = JSON.parse(output.toString('utf8'));
  assert.ok(reply && (Array.isArray(reply.ok) || reply.error), label + ': malformed callback reply');
  if (reply.error) throw new Error(label + ': plugin returned ' + JSON.stringify(reply.error));
  return reply.ok;
}

const generation = { media: '0', seek: '0', context: '0' };
function windowEvent(body) {
  return { event: 'window', window: '42', generation, body };
}
function latestTask(predicate, description) {
  for (let i = submittedTasks.length - 1; i >= 0; i--) {
    if (predicate(submittedTasks[i].task)) return submittedTasks[i];
  }
  throw new Error('Missing submitted task: ' + description);
}
function completeHttpStart(operationId, url, streamHandle, label) {
  const before = submittedTasks.length;
  callEvent(windowEvent({
    event: 'completed',
    operation_id: operationId,
    generation,
    result: { ok: {
      state: 'response',
      stream_handle: String(streamHandle),
      status: 200,
      url,
      headers: [],
      written: null,
    } },
  }), label);
  const row = submittedTasks.slice(before).find(x => x.task.operation === 'http_read');
  assert.ok(row, label + ': plugin did not submit HttpRead');
  return row;
}
function completeRead(operationId, streamHandle, body, label) {
  const blobId = addBlob(body);
  callEvent(windowEvent({
    event: 'completed',
    operation_id: operationId,
    generation,
    result: { ok: { eof: true, text: false, blob: blobId } },
  }), label);
  return streamHandle;
}

async function main() {
  const loaded = await WebAssembly.instantiate(wasmBytes, imports);
  instance = loaded.instance;
  memory = instance.exports.memory;
  assert.equal(instance.exports.iris_abi_version(), 2);

  const init = callEvent({
    event: 'init', protocol: 2, abi: 2, api_version: '0.0.9', host_version: '0.0.67',
    role: 'control', generation, capabilities: ['media_source', 'url_resolver', 'net_http'], snapshot: null,
  }, 'Init');
  assert.equal(init.length, 0);

  const browse = callEvent(windowEvent({
    event: 'source_browse', request_id: '100', source_id: 'recommend',
    folder_id: null, page: null, query: null, filters: {},
  }), 'SourceBrowse');
  assert.equal(browse.length, 0);

  const guestStart = latestTask(
    task => task.operation === 'http_start' && task.url.includes('/account/register_guest'),
    'guest registration HttpStart',
  );
  assert.equal(guestStart.task.method, 'POST');
  const guestRead = completeHttpStart(guestStart.id, guestStart.task.url, 9001, 'GuestHttpStartCompleted');
  const guestBody = Buffer.from(JSON.stringify({ ret: 1, mid: 123456, token: 'guest-token', pw: 'guest-pw' }));
  completeRead(guestRead.id, 9001, guestBody, 'GuestBodyCompleted');

  const feedStart = latestTask(
    task => task.operation === 'http_start' && task.url.includes('/index/recommend'),
    'recommendation HttpStart',
  );
  assert.equal(feedStart.task.method, 'POST');
  const feedRead = completeHttpStart(feedStart.id, feedStart.task.url, 9002, 'FeedHttpStartCompleted');
  const feedBody = Buffer.from(JSON.stringify({
    ret: 1,
    data: { list: [
      {
        id: 123,
        content: '测试视频',
        member: { name: '皮友' },
        imgs: [{ id: 9001, video: 1 }],
        videos: { '9001': { url: 'https://video03.szsttkj.com/video/test.mp4' } },
      },
      {
        id: 124,
        content: '测试图片',
        member: { name: '皮友B' },
        imgs: [{ id: 9002, video: 0, url: 'https://file.ippzone.com/img/view/id/9002.jpg' }],
      },
    ] },
  }));
  const blobId = addBlob(feedBody);
  const pageCommands = callEvent(windowEvent({
    event: 'completed', operation_id: feedRead.id, generation,
    result: { ok: { eof: true, text: false, blob: blobId } },
  }), 'FeedBodyCompleted');

  assert.equal(pageCommands.length, 1);
  assert.equal(pageCommands[0].command, 'provide_source_page');
  const page = pageCommands[0].page;
  assert.equal(page.source_id, 'recommend');
  assert.equal(page.entries.length, 2);
  assert.equal(page.entries[0].kind, 'video');
  assert.equal(page.entries[1].kind, 'photo');
  assert.equal(page.next_page, 'down:1');
  console.log('PASS: Wasm init -> guest registration -> recommendation -> video/photo SourcePage');
}

main().catch(error => {
  console.error(error && error.stack ? error.stack : String(error));
  process.exitCode = 1;
});
