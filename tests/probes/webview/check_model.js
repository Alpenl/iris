"use strict";

// Run only the same decoder as the pinned page, without a DOM or a WebGL context.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const {decode} = require("./model.js");
const sample = fs.readFileSync(0);
const vertices = decode(sample);
assert.equal(vertices.length, 36);
assert.deepEqual(Array.from(vertices.subarray(0, 3)), [-0.75, -0.5, 0.5]);
assert.deepEqual(Array.from(vertices.subarray(-3)), [0.25, 0.5, 0.25]);

let rejected = 0;
function refuse(bytes) {
    assert.throws(() => decode(bytes), /invalid|unsupported/);
    rejected++;
}
function changed(edit) {
    const length = sample.readUInt32LE(12);
    const object = JSON.parse(sample.subarray(20, 20 + length));
    edit(object);
    // Repair the GLB envelope. Refusal must come from the document or geometry.
    let json = JSON.stringify(object);
    json += " ".repeat((4 - json.length % 4) % 4);
    const changed = Buffer.concat([sample.subarray(0, 20), Buffer.from(json), sample.subarray(20 + length)]);
    changed.writeUInt32LE(changed.length, 8);
    changed.writeUInt32LE(json.length, 12);
    return changed;
}
for (const edit of [
    x => { x.images = [{uri: "iris-blocked://outside.invalid/image.png"}]; },
    x => { x.buffers[0].uri = "mesh.bin"; },
    x => { x.extensionsUsed = ["other"]; },
    x => { x.bufferViews[0].byteOffset = 4; },
    x => { x.bufferViews[0].byteLength = 4; },
    x => { x.buffers[0].byteLength = 4; },
    x => { x.nodes = [{mesh: 0, children: [0]}]; },
    x => { x.meshes[0].primitives[0].attributes.NORMAL = 0; },
    x => { x.accessors[0].componentType = 5121; },
    x => { x.accessors[0].count *= 65536; },
    x => { x.accessors[0].max[0] = 0.25; },
]) refuse(changed(edit));
for (const offset of [0, 4, 8, 12, 16, 20 + sample.readUInt32LE(12), 24 + sample.readUInt32LE(12)]) {
    const bad = Buffer.from(sample);
    bad.writeUInt32LE(0xffffffff, offset);
    refuse(bad);
}
for (const value of [NaN, Infinity, -1.5]) {
    const bad = Buffer.from(sample);
    bad.writeFloatLE(value, bad.length - 4);
    refuse(bad);
}
refuse(sample.subarray(1));
refuse(Buffer.concat([sample, Buffer.alloc(8192)]));
process.stdout.write(JSON.stringify({vertices: vertices.length / 3, rejected}));
