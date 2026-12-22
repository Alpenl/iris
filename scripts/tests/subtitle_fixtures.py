"""Deterministic offline plugin fixtures for Contract 3 desktop E2E tests.

Builds two `.irisplugin` archives in pure Python (no `rustc`, `wasm32`, or
network access required so desktop CI runners without wasm toolchains can run
`--workbench-suite` and `--workbench-subtitle` directly):

1. `test.media-tools-slot.irisplugin` — pure declarative (`entry: null`, zero
   Wasm) `component_slots` plugin mounting into `media.tools` slots (e.g.
   `example.deep-cinema`'s `tools` slot). Deliberately reuses node IDs
   (`controls`, `transport`) present in `deep-cinema` to exercise host element
   ID and button-polarity scoping, plus a `translate_track` button.
2. `test.local-translator.irisplugin` — `LocalOnly` subtitle translator
   (`permissions: ["subtitle_translate"]`, zero network capabilities, zero
   endpoints) backed by a minimal ABI v2 WebAssembly 1.0 guest that checks
   `host_blob_len(source_blob) > 0`, echoes live `request_id`, `media`,
   `generation`, and `target_lang`, creates a WebVTT blob via `host_blob_new`,
   and returns `HostCommand::SubmitTranslatedSubtitle`.
"""

import json
from pathlib import Path
import runpy
import tempfile
import zipfile

SLOT_PLUGIN_ID = "test.media-tools-slot"
LOCAL_TRANSLATOR_PLUGIN_ID = "test.local-translator"
LOCAL_TRANSLATOR_LABEL = "Local Translated"
LOCAL_TRANSLATOR_DISCLOSURE = (
    "Fixture translates subtitles strictly inside the local sandbox with zero network access."
)
LOCAL_TRANSLATED_VTT = (
    "WEBVTT\n\n"
    "00:00:00.500 --> 00:00:04.500\n"
    "Local sandbox translated cue\n"
)

# WebAssembly 1.0 value types & block types
I32 = 0x7F
I64 = 0x7E
VOID = 0x40

# WebAssembly 1.0 opcodes used by the minimal ABI v2 guest
UNREACHABLE = 0x00
BLOCK = 0x02
LOOP = 0x03
IF = 0x04
END = 0x0B
BR = 0x0C
BR_IF = 0x0D
RETURN = 0x0F
CALL = 0x10
LOCAL_GET = 0x20
LOCAL_SET = 0x21
GLOBAL_GET = 0x23
GLOBAL_SET = 0x24
I32_LOAD8_U = 0x2D
I32_STORE8 = 0x3A
I32_CONST = 0x41
I64_CONST = 0x42
I32_EQ = 0x46
I32_NE = 0x47
I32_GT_U = 0x4B
I32_GE_S = 0x4E
I32_GE_U = 0x4F
I64_EQZ = 0x50
I64_LT_S = 0x53
I64_LE_S = 0x57
I32_ADD = 0x6A
I32_SUB = 0x6B
I64_ADD = 0x7C
I64_MUL = 0x7E
I64_DIV_U = 0x80
I64_REM_U = 0x82
I64_OR = 0x84
I64_SHL = 0x86
I32_WRAP_I64 = 0xA7
I64_EXTEND_I32_U = 0xAD


def _plugin_api_version() -> str:
    return runpy.run_path(
        str(Path(__file__).resolve().parents[1] / "iris-plugin.py")
    )["PLUGIN_API_VERSION"]


def _uleb128(value: int) -> bytes:
    if value < 0:
        raise ValueError(f"negative uleb128: {value}")
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        if value:
            out.append(byte | 0x80)
        else:
            out.append(byte)
            return bytes(out)


def _sleb128(value: int) -> bytes:
    out = bytearray()
    while True:
        byte = value & 0x7F
        value >>= 7
        done = (value == 0 and (byte & 0x40) == 0) or (value == -1 and (byte & 0x40) != 0)
        out.append(byte if done else (byte | 0x80))
        if done:
            return bytes(out)


def _vec(items: list[bytes]) -> bytes:
    return _uleb128(len(items)) + b"".join(items)


def _name(text: str) -> bytes:
    raw = text.encode("utf-8")
    return _uleb128(len(raw)) + raw


def _section(section_id: int, payload: bytes) -> bytes:
    return bytes([section_id]) + _uleb128(len(payload)) + payload


def _func_type(params: list[int], results: list[int]) -> bytes:
    return b"\x60" + _uleb128(len(params)) + bytes(params) + _uleb128(len(results)) + bytes(results)


def _code_body(local_decls: list[tuple[int, int]], body: bytes) -> bytes:
    locals_bin = _vec([_uleb128(count) + bytes([vtype]) for count, vtype in local_decls])
    raw = locals_bin + body + bytes([END])
    return _uleb128(len(raw)) + raw


class _Expr:
    """Minimal symbolic WebAssembly 1.0 instruction emitter."""

    def __init__(self) -> None:
        self.buf = bytearray()

    def op(self, *opcodes: int) -> "_Expr":
        self.buf.extend(opcodes)
        return self

    def i32(self, value: int) -> "_Expr":
        self.buf.append(I32_CONST)
        self.buf.extend(_sleb128(value))
        return self

    def i64(self, value: int) -> "_Expr":
        self.buf.append(I64_CONST)
        self.buf.extend(_sleb128(value))
        return self

    def local_get(self, index: int) -> "_Expr":
        self.buf.append(LOCAL_GET)
        self.buf.extend(_uleb128(index))
        return self

    def local_set(self, index: int) -> "_Expr":
        self.buf.append(LOCAL_SET)
        self.buf.extend(_uleb128(index))
        return self

    def global_get(self, index: int) -> "_Expr":
        self.buf.append(GLOBAL_GET)
        self.buf.extend(_uleb128(index))
        return self

    def global_set(self, index: int) -> "_Expr":
        self.buf.append(GLOBAL_SET)
        self.buf.extend(_uleb128(index))
        return self

    def call(self, func_index: int) -> "_Expr":
        self.buf.append(CALL)
        self.buf.extend(_uleb128(func_index))
        return self

    def br(self, depth: int) -> "_Expr":
        self.buf.append(BR)
        self.buf.extend(_uleb128(depth))
        return self

    def br_if(self, depth: int) -> "_Expr":
        self.buf.append(BR_IF)
        self.buf.extend(_uleb128(depth))
        return self

    def load8_u(self, offset: int = 0) -> "_Expr":
        self.buf.append(I32_LOAD8_U)
        self.buf.extend(_uleb128(0))  # align=0 (1-byte)
        self.buf.extend(_uleb128(offset))
        return self

    def store8(self, offset: int = 0) -> "_Expr":
        self.buf.append(I32_STORE8)
        self.buf.extend(_uleb128(0))
        self.buf.extend(_uleb128(offset))
        return self

    def block(self, block_type: int = VOID) -> "_Expr":
        self.buf.extend([BLOCK, block_type])
        return self

    def loop(self, block_type: int = VOID) -> "_Expr":
        self.buf.extend([LOOP, block_type])
        return self

    def if_(self, block_type: int = VOID) -> "_Expr":
        self.buf.extend([IF, block_type])
        return self

    def end(self) -> "_Expr":
        self.buf.append(END)
        return self

    def bytes(self) -> bytes:
        return bytes(self.buf)


def build_local_only_translator_wasm(translated_vtt: str = LOCAL_TRANSLATED_VTT) -> bytes:
    """Assemble the ABI v2 LocalOnly subtitle translator WebAssembly binary."""
    # Pack static UTF-8 slices starting at linear memory offset 1024.
    data_blob = bytearray()
    base_off = 1024

    def put(text: str) -> tuple[int, int]:
        raw = text.encode("utf-8")
        off = base_off + len(data_blob)
        data_blob.extend(raw)
        return off, len(raw)

    off_vtt, len_vtt = put(translated_vtt)
    off_empty, len_empty = put('{"ok":[]}')
    off_k_sub_req, len_k_sub_req = put('"subtitle_translate_request"')
    off_k_req_id, len_k_req_id = put('"request_id":"')
    off_k_media, len_k_media = put('"media":"')
    off_k_gen, len_k_gen = put('"generation":')
    off_k_lang, len_k_lang = put('"target_lang":"')
    off_k_src_blob, len_k_src_blob = put('"source_blob":"')

    off_s1, len_s1 = put('{"ok":[{"command":"submit_translated_subtitle","request_id":"')
    off_s2, len_s2 = put('","media":"')
    off_s3, len_s3 = put('","generation":')
    off_s4, len_s4 = put(f',"label":"{LOCAL_TRANSLATOR_LABEL}","lang":"')
    off_s5, len_s5 = put('","format":"web_vtt","subtitle_blob":"')
    off_s6, len_s6 = put('"}]}')
    assert base_off + len(data_blob) < 8192

    # Scratch linear memory layout (4..8 pages = 256 KiB..512 KiB):
    #   8192..8256:  request_id digits
    #   8256..8320:  media digits
    #   8320..8448:  generation JSON object {...}
    #   8448..8512:  target_lang tag
    #   8512..8576:  source_blob digits
    #   8576..8640:  output subtitle_blob digits
    #  16384..32768: response JSON buffer
    #  32768..:      iris_alloc input buffer
    BUF_REQ = 8192
    BUF_MEDIA = 8256
    BUF_GEN = 8320
    BUF_LANG = 8448
    BUF_SRC_BLOB = 8512
    BUF_OUT_BLOB = 8576
    OUT_START = 16384
    ALLOC_BASE = 32768

    # Function type table indices
    TY_I32_I32_TO_I64 = 0        # host_blob_new, iris_on_event
    TY_I64_TO_I64 = 1            # host_blob_len
    TY_TO_I32 = 2                # iris_abi_version
    TY_I32_TO_I32 = 3            # iris_alloc
    TY_I32_I32_TO_VOID = 4       # iris_dealloc, append
    TY_4I32_TO_I32 = 5           # find, copy_until
    TY_I32_I32_TO_I64_PARSE = 0  # parse_u64 shares (i32, i32) -> i64
    TY_I64_I32_TO_I32 = 6        # fmt_u64

    types = [
        _func_type([I32, I32], [I64]),
        _func_type([I64], [I64]),
        _func_type([], [I32]),
        _func_type([I32], [I32]),
        _func_type([I32, I32], []),
        _func_type([I32, I32, I32, I32], [I32]),
        _func_type([I64, I32], [I32]),
    ]

    # Function index table:
    # 0: import iris_v2.host_blob_new
    # 1: import iris_v2.host_blob_len
    # 2: export iris_abi_version
    # 3: export iris_alloc
    # 4: export iris_dealloc
    # 5: $find(hp, hl, np, nl) -> i32 (offset right after needle, or -1)
    # 6: $copy_until(src, end, dst, delim) -> i32 (bytes copied before delim)
    # 7: $parse_u64(ptr, len) -> i64
    # 8: $fmt_u64(val, dst) -> i32
    # 9: $append(src, len)
    # 10: export iris_on_event(ptr, len) -> i64
    FN_BLOB_NEW = 0
    FN_BLOB_LEN = 1
    FN_ABI = 2
    FN_ALLOC = 3
    FN_DEALLOC = 4
    FN_FIND = 5
    FN_COPY_UNTIL = 6
    FN_PARSE_U64 = 7
    FN_FMT_U64 = 8
    FN_APPEND = 9
    FN_ON_EVENT = 10

    GLB_OUT_POS = 0

    func_type_indices = [
        TY_TO_I32,
        TY_I32_TO_I32,
        TY_I32_I32_TO_VOID,
        TY_4I32_TO_I32,
        TY_4I32_TO_I32,
        TY_I32_I32_TO_I64_PARSE,
        TY_I64_I32_TO_I32,
        TY_I32_I32_TO_VOID,
        TY_I32_I32_TO_I64,
    ]

    # 2: iris_abi_version() -> 2
    body_abi = _code_body([], _Expr().i32(2).bytes())

    # 3: iris_alloc(n) -> ALLOC_BASE
    body_alloc = _code_body([], _Expr().i32(ALLOC_BASE).bytes())

    # 4: iris_dealloc(ptr, n) -> ()
    body_dealloc = _code_body([], b"")

    # 5: $find(hp=0, hl=1, np=2, nl=3) -> i32; locals: i=4, j=5, lim=6
    e = _Expr()
    e.local_get(3).local_get(1).op(I32_GT_U).if_().i32(-1).op(RETURN).end()
    e.local_get(1).local_get(3).op(I32_SUB).local_set(6)
    e.block().loop()
    e.local_get(4).local_get(6).op(I32_GT_U).br_if(1)
    e.i32(0).local_set(5)
    e.block().loop()
    e.local_get(5).local_get(3).op(I32_EQ).if_()
    e.local_get(0).local_get(4).op(I32_ADD).local_get(3).op(I32_ADD).op(RETURN)
    e.end()
    e.local_get(0).local_get(4).op(I32_ADD).local_get(5).op(I32_ADD).load8_u()
    e.local_get(2).local_get(5).op(I32_ADD).load8_u()
    e.op(I32_NE).br_if(1)
    e.local_get(5).i32(1).op(I32_ADD).local_set(5)
    e.br(0).end().end()
    e.local_get(4).i32(1).op(I32_ADD).local_set(4)
    e.br(0).end().end()
    e.i32(-1)
    body_find = _code_body([(3, I32)], e.bytes())

    # 6: $copy_until(src=0, end=1, dst=2, delim=3) -> i32; locals: n=4, b=5
    e = _Expr()
    e.block().loop()
    e.local_get(0).local_get(4).op(I32_ADD).local_get(1).op(I32_GE_U).br_if(1)
    e.local_get(0).local_get(4).op(I32_ADD).load8_u().local_set(5)
    e.local_get(5).local_get(3).op(I32_EQ).br_if(1)
    e.local_get(2).local_get(4).op(I32_ADD).local_get(5).store8()
    e.local_get(4).i32(1).op(I32_ADD).local_set(4)
    e.br(0).end().end()
    e.local_get(4)
    body_copy_until = _code_body([(2, I32)], e.bytes())

    # 7: $parse_u64(ptr=0, len=1) -> i64; locals: i=2(i32), d=3(i32), acc=4(i64)
    e = _Expr()
    e.block().loop()
    e.local_get(2).local_get(1).op(I32_GE_U).br_if(1)
    e.local_get(0).local_get(2).op(I32_ADD).load8_u().i32(48).op(I32_SUB).local_set(3)
    e.local_get(4).i64(10).op(I64_MUL).local_get(3).op(I64_EXTEND_I32_U).op(I64_ADD).local_set(4)
    e.local_get(2).i32(1).op(I32_ADD).local_set(2)
    e.br(0).end().end()
    e.local_get(4)
    body_parse_u64 = _code_body([(2, I32), (1, I64)], e.bytes())

    # 8: $fmt_u64(v=0(i64), dst=1(i32)) -> i32; locals: len=2, i=3, j=4, tmp=5
    e = _Expr()
    e.local_get(0).op(I64_EQZ).if_()
    e.local_get(1).i32(48).store8().i32(1).op(RETURN)
    e.end()
    e.block().loop()
    e.local_get(0).op(I64_EQZ).br_if(1)
    e.local_get(1).local_get(2).op(I32_ADD)
    e.i32(48).local_get(0).i64(10).op(I64_REM_U).op(I32_WRAP_I64).op(I32_ADD).store8()
    e.local_get(0).i64(10).op(I64_DIV_U).local_set(0)
    e.local_get(2).i32(1).op(I32_ADD).local_set(2)
    e.br(0).end().end()
    # Reverse digits in place
    e.i32(0).local_set(3)
    e.local_get(2).i32(1).op(I32_SUB).local_set(4)
    e.block().loop()
    e.local_get(3).local_get(4).op(I32_GE_S).br_if(1)
    e.local_get(1).local_get(3).op(I32_ADD).load8_u().local_set(5)
    e.local_get(1).local_get(3).op(I32_ADD)
    e.local_get(1).local_get(4).op(I32_ADD).load8_u().store8()
    e.local_get(1).local_get(4).op(I32_ADD).local_get(5).store8()
    e.local_get(3).i32(1).op(I32_ADD).local_set(3)
    e.local_get(4).i32(1).op(I32_SUB).local_set(4)
    e.br(0).end().end()
    e.local_get(2)
    body_fmt_u64 = _code_body([(4, I32)], e.bytes())

    # 9: $append(src=0, len=1); local: i=2
    e = _Expr()
    e.block().loop()
    e.local_get(2).local_get(1).op(I32_GE_U).br_if(1)
    e.global_get(GLB_OUT_POS).local_get(2).op(I32_ADD)
    e.local_get(0).local_get(2).op(I32_ADD).load8_u().store8()
    e.local_get(2).i32(1).op(I32_ADD).local_set(2)
    e.br(0).end().end()
    e.global_get(GLB_OUT_POS).local_get(1).op(I32_ADD).global_set(GLB_OUT_POS)
    body_append = _code_body([(1, I32)], e.bytes())

    # 10: iris_on_event(ptr=0, len=1) -> i64
    # locals i32: base=2, tail_len=3, end=4, pos=5, req_len=6, media_len=7,
    #             gen_len=8, lang_len=9, src_len=10, blen=11
    # locals i64: bid=12
    L_PTR, L_LEN = 0, 1
    L_BASE, L_TAIL, L_END, L_POS = 2, 3, 4, 5
    L_REQ, L_MEDIA, L_GEN, L_LANG, L_SRC, L_BLEN = 6, 7, 8, 9, 10, 11
    L_BID = 12

    e = _Expr()
    e.local_get(L_PTR).local_get(L_LEN).op(I32_ADD).local_set(L_END)
    e.local_get(L_PTR).local_get(L_LEN).i32(off_k_sub_req).i32(len_k_sub_req).call(FN_FIND).local_set(L_BASE)
    e.local_get(L_BASE).i32(0).op(I32_GE_S).if_()
    e.local_get(L_END).local_get(L_BASE).op(I32_SUB).local_set(L_TAIL)

    def extract(key_off: int, key_len: int, dst: int, delim: int, len_local: int) -> None:
        e.local_get(L_BASE).local_get(L_TAIL).i32(key_off).i32(key_len).call(FN_FIND).local_set(L_POS)
        # If pos == -1 (not found), trap loudly so schema drift never produces malformed JSON.
        e.local_get(L_POS).i32(-1).op(I32_EQ).if_().op(UNREACHABLE).end()
        e.local_get(L_POS).local_get(L_END).i32(dst).i32(delim).call(FN_COPY_UNTIL).local_set(len_local)

    extract(off_k_req_id, len_k_req_id, BUF_REQ, ord('"'), L_REQ)
    extract(off_k_media, len_k_media, BUF_MEDIA, ord('"'), L_MEDIA)
    # Copy generation JSON object `{...` up to `}`, then append closing `}`.
    extract(off_k_gen, len_k_gen, BUF_GEN, ord("}"), L_GEN)
    e.i32(BUF_GEN).local_get(L_GEN).op(I32_ADD).i32(ord("}")).store8()
    e.local_get(L_GEN).i32(1).op(I32_ADD).local_set(L_GEN)
    extract(off_k_lang, len_k_lang, BUF_LANG, ord('"'), L_LANG)
    extract(off_k_src_blob, len_k_src_blob, BUF_SRC_BLOB, ord('"'), L_SRC)

    # LocalOnly invariant: guest MUST receive a readable plaintext blob (`host_blob_len > 0`).
    e.i32(BUF_SRC_BLOB).local_get(L_SRC).call(FN_PARSE_U64).call(FN_BLOB_LEN)
    e.i64(0).op(I64_LE_S).if_().op(UNREACHABLE).end()

    # Allocate translated WebVTT blob and trap if host rejects allocation.
    e.i32(off_vtt).i32(len_vtt).call(FN_BLOB_NEW).local_set(L_BID)
    e.local_get(L_BID).i64(0).op(I64_LT_S).if_().op(UNREACHABLE).end()
    e.local_get(L_BID).i32(BUF_OUT_BLOB).call(FN_FMT_U64).local_set(L_BLEN)

    # Build {"ok":[{"command":"submit_translated_subtitle", ...}]}
    e.i32(OUT_START).global_set(GLB_OUT_POS)
    e.i32(off_s1).i32(len_s1).call(FN_APPEND)
    e.i32(BUF_REQ).local_get(L_REQ).call(FN_APPEND)
    e.i32(off_s2).i32(len_s2).call(FN_APPEND)
    e.i32(BUF_MEDIA).local_get(L_MEDIA).call(FN_APPEND)
    e.i32(off_s3).i32(len_s3).call(FN_APPEND)
    e.i32(BUF_GEN).local_get(L_GEN).call(FN_APPEND)
    e.i32(off_s4).i32(len_s4).call(FN_APPEND)
    e.i32(BUF_LANG).local_get(L_LANG).call(FN_APPEND)
    e.i32(off_s5).i32(len_s5).call(FN_APPEND)
    e.i32(BUF_OUT_BLOB).local_get(L_BLEN).call(FN_APPEND)
    e.i32(off_s6).i32(len_s6).call(FN_APPEND)

    # Return packed (OUT_START << 32) | (out_pos - OUT_START)
    e.i64(OUT_START).i64(32).op(I64_SHL)
    e.global_get(GLB_OUT_POS).i32(OUT_START).op(I32_SUB).op(I64_EXTEND_I32_U)
    e.op(I64_OR).op(RETURN)
    e.end()

    # Default response for all other events: {"ok":[]}
    e.i64(off_empty).i64(32).op(I64_SHL).i64(len_empty).op(I64_OR)
    body_on_event = _code_body([(10, I32), (1, I64)], e.bytes())

    # Assemble Wasm 1.0 binary sections in canonical order:
    # 1: Type, 2: Import, 3: Function, 5: Memory, 6: Global, 7: Export, 10: Code, 11: Data
    sec_type = _section(1, _vec(types))
    sec_import = _section(
        2,
        _vec([
            _name("iris_v2") + _name("host_blob_new") + b"\x00" + _uleb128(TY_I32_I32_TO_I64),
            _name("iris_v2") + _name("host_blob_len") + b"\x00" + _uleb128(TY_I64_TO_I64),
        ]),
    )
    sec_func = _section(3, _vec([_uleb128(idx) for idx in func_type_indices]))
    # Memory: flags=0x01 (has min and max), min=4 pages, max=8 pages
    sec_memory = _section(5, _vec([b"\x01" + _uleb128(4) + _uleb128(8)]))
    # Global 0: mut i32 = OUT_START
    sec_global = _section(
        6,
        _vec([bytes([I32, 0x01]) + _Expr().i32(OUT_START).bytes() + bytes([END])]),
    )
    sec_export = _section(
        7,
        _vec([
            _name("memory") + b"\x02" + _uleb128(0),
            _name("iris_abi_version") + b"\x00" + _uleb128(FN_ABI),
            _name("iris_alloc") + b"\x00" + _uleb128(FN_ALLOC),
            _name("iris_dealloc") + b"\x00" + _uleb128(FN_DEALLOC),
            _name("iris_on_event") + b"\x00" + _uleb128(FN_ON_EVENT),
        ]),
    )
    sec_code = _section(
        10,
        _vec([
            body_abi,
            body_alloc,
            body_dealloc,
            body_find,
            body_copy_until,
            body_parse_u64,
            body_fmt_u64,
            body_append,
            body_on_event,
        ]),
    )
    # Active data segment 0 at memory 0, offset `base_off`
    data_seg = (
        b"\x00"
        + _Expr().i32(base_off).bytes()
        + bytes([END])
        + _uleb128(len(data_blob))
        + bytes(data_blob)
    )
    sec_data = _section(11, _vec([data_seg]))

    return (
        b"\x00asm\x01\x00\x00\x00"
        + sec_type
        + sec_import
        + sec_func
        + sec_memory
        + sec_global
        + sec_export
        + sec_code
        + sec_data
    )


def _write_deterministic_plugin(target: Path, parts: dict[str, bytes]) -> Path:
    target = Path(target).resolve()
    target.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=target.parent) as scratch:
        staged = Path(scratch) / target.name
        with zipfile.ZipFile(staged, "w", compression=zipfile.ZIP_STORED) as archive:
            for name in sorted(parts):
                entry = zipfile.ZipInfo(name, (1980, 1, 1, 0, 0, 0))
                entry.create_system = 3
                entry.external_attr = 0o100644 << 16
                archive.writestr(entry, parts[name])
        staged.replace(target)
    return target


def build_component_slot_fixture(directory: Path) -> Path:
    """Build a pure-declarative `media.tools` component_slots `.irisplugin`."""
    manifest = {
        "id": SLOT_PLUGIN_ID,
        "name": "Media Tools Slot Fixture",
        "version": "0.1.0",
        "api_version": _plugin_api_version(),
        "protocol": 2,
        "abi": 2,
        "entry": None,
        "permissions": [],
        "component_slots": [
            {
                "id": "quick_tools",
                "slot_kind": "media.tools",
                "view": "assets/slot.json",
                "title": "Quick Media Tools",
            }
        ],
    }
    # Deliberately reuse `controls` and `transport` IDs from `deep-cinema`
    # to verify host element-ID and button-polarity scoping across slots.
    slot_view = {
        "kind": "flow",
        "id": "controls",
        "direction": "row",
        "gap": 6.0,
        "children": [
            {
                "kind": "button",
                "id": "transport",
                "action": "toggle_playback",
                "label": {"value": "Slot Play"},
            },
            {
                "kind": "button",
                "id": "slot-translate",
                "action": "translate_track",
                "label": {"value": "Slot Translate"},
            },
        ],
    }
    return _write_deterministic_plugin(
        Path(directory) / f"{SLOT_PLUGIN_ID}.irisplugin",
        {
            "plugin.json": (json.dumps(manifest, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8"),
            "assets/slot.json": (json.dumps(slot_view, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8"),
        },
    )


def build_local_only_translator_fixture(directory: Path) -> Path:
    """Build a `LocalOnly` subtitle translator `.irisplugin` (zero network caps)."""
    manifest = {
        "id": LOCAL_TRANSLATOR_PLUGIN_ID,
        "name": "Local Subtitle Translator Fixture",
        "version": "0.1.0",
        "api_version": _plugin_api_version(),
        "protocol": 2,
        "abi": 2,
        "entry": "plugin.wasm",
        "permissions": ["subtitle_translate"],
        "subtitle_transfer": {
            "mode": "local_only",
            "endpoints": [],
            "max_payload_bytes": 65536,
            "disclosure": LOCAL_TRANSLATOR_DISCLOSURE,
        },
    }
    return _write_deterministic_plugin(
        Path(directory) / f"{LOCAL_TRANSLATOR_PLUGIN_ID}.irisplugin",
        {
            "plugin.json": (json.dumps(manifest, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8"),
            "plugin.wasm": build_local_only_translator_wasm(),
        },
    )
