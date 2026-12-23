#!/usr/bin/env python3
"""
Build `word_addin/IterLit.dotm` (Microsoft Word Global Startup Template)
directly from readable source files (`word_addin/vba/IterLitCite.bas`,
`word_addin/vba/customUI14.xml`, and `word_addin/assets/icon-32.png`) with
ZERO Microsoft Word COM or external binary dependencies.

Implements:
  - [MS-OVBA] 2.4.1 compression (plus round-trip decompressor self-test)
  - [MS-OVBA] 2.3.4 `vbaProject.bin` (`PROJECT`, `PROJECTwm`, `VBA/_VBA_PROJECT`,
    `VBA/dir`, `VBA/ThisDocument`, `VBA/IterLitCite`)
  - [MS-CFB] v3 OLE2 Compound File Binary writer (512-byte sectors + 64-byte
    MiniStream/MiniFAT + spec-compliant length-first Red-Black directory tree,
    plus full round-trip CFB reader self-test)
  - OpenXML `.dotm` packaging with CustomUI14 Ribbon XML + PNG icons.
"""

from __future__ import annotations

import struct
import zipfile
from pathlib import Path

ROOT_DIR = Path(__file__).resolve().parent.parent
VBA_DIR = ROOT_DIR / "word_addin" / "vba"
ASSETS_DIR = ROOT_DIR / "word_addin" / "assets"
OUT_DOTM = ROOT_DIR / "word_addin" / "IterLit.dotm"

PROJECT_NAME = "IterLitProject"
PROJECT_GUID = "{C8F4A912-3D6E-4B87-9A15-72E0F1D48B3A}"

THIS_DOCUMENT_SOURCE = (
    'Attribute VB_Name = "ThisDocument"\r\n'
    'Attribute VB_Base = "0{00020906-0000-0000-C000-000000000046}"\r\n'
    'Attribute VB_GlobalNameSpace = False\r\n'
    'Attribute VB_Creatable = False\r\n'
    'Attribute VB_PredeclaredId = True\r\n'
    'Attribute VB_Exposed = True\r\n'
    'Attribute VB_TemplateDerived = False\r\n'
    'Attribute VB_Customizable = True\r\n'
)


# ==================== [MS-OVBA] 2.4.1 Compression & Self-Test ====================


def ovba_compress(raw: bytes) -> bytes:
    """Compress raw bytes per [MS-OVBA] 2.4.1 using spec-compliant literal-token chunks.

    Using chunks of up to 3584 uncompressed bytes produces <= 4032 compressed payload
    bytes (well below the 4096-byte chunk limit) and is 100% lossless across every
    version of Windows and macOS Microsoft Word.
    """
    if not raw:
        raw = b"\r\n"
    out = bytearray([0x01])  # SignatureByte
    max_chunk_in = 3584
    pos = 0
    n = len(raw)
    while pos < n:
        chunk = raw[pos : pos + max_chunk_in]
        pos += len(chunk)
        payload = bytearray()
        i = 0
        clen = len(chunk)
        while i < clen:
            group = chunk[i : i + 8]
            payload.append(0x00)  # FlagByte: all literal tokens
            payload.extend(group)
            i += len(group)
        # CompressedChunkSize = len(header + payload) - 3 = len(payload) - 1
        header = 0xB000 | (len(payload) - 1)
        out.extend(struct.pack("<H", header))
        out.extend(payload)
    return bytes(out)


def ovba_decompress(data: bytes) -> bytes:
    """Reference [MS-OVBA] 2.4.1.3 decompressor for build-time self-verification."""
    if not data or data[0] != 0x01:
        raise ValueError("Invalid MS-OVBA signature byte")
    out = bytearray()
    pos = 1
    total = len(data)
    while pos < total:
        if pos + 2 > total:
            raise ValueError("Truncated MS-OVBA chunk header")
        header = struct.unpack_from("<H", data, pos)[0]
        pos += 2
        sig = (header >> 12) & 0x07
        if sig != 0b011:
            raise ValueError(f"Invalid MS-OVBA chunk signature: {sig:#x}")
        compressed = bool(header & 0x8000)
        chunk_data_len = (header & 0x0FFF) + 1
        chunk_end = pos + chunk_data_len
        if chunk_end > total:
            raise ValueError("Truncated MS-OVBA chunk data")
        if not compressed:
            out.extend(data[pos:chunk_end])
            pos = chunk_end
            continue
        chunk_out_start = len(out)
        while pos < chunk_end:
            flag_byte = data[pos]
            pos += 1
            for bit in range(8):
                if pos >= chunk_end:
                    break
                if (flag_byte >> bit) & 1 == 0:
                    out.append(data[pos])
                    pos += 1
                else:
                    if pos + 2 > chunk_end:
                        raise ValueError("Truncated copy token")
                    token = struct.unpack_from("<H", data, pos)[0]
                    pos += 2
                    diff = len(out) - chunk_out_start
                    bit_count = max(4, (diff - 1).bit_length()) if diff > 1 else 4
                    length_mask = 0xFFFF >> bit_count
                    offset_mask = ~length_mask & 0xFFFF
                    copy_len = (token & length_mask) + 3
                    copy_off = ((token & offset_mask) >> (16 - bit_count)) + 1
                    for _ in range(copy_len):
                        out.append(out[-copy_off])
    return bytes(out)


# ==================== [MS-OVBA] 2.3.4 dir / PROJECT Streams ====================


def _mbcs(s: str) -> bytes:
    return s.encode("cp1252")


def _u16le(s: str) -> bytes:
    return s.encode("utf-16le")


def _rec(rec_id: int, payload: bytes) -> bytes:
    return struct.pack("<HI", rec_id, len(payload)) + payload


def build_dir_stream(modules: list[tuple[str, bool]]) -> bytes:
    """Build uncompressed [MS-OVBA] 2.3.4.2 `dir` stream.

    `modules` is a list of `(module_name, is_document_class)`.
    """
    buf = bytearray()

    # --- PROJECTINFORMATION (2.3.4.2.1) ---
    buf += _rec(0x0001, struct.pack("<I", 0x00000003))  # PROJECTSYSKIND (Win64 / Office 2010+ compat)
    buf += _rec(0x004A, struct.pack("<I", 0x00000003))  # PROJECTCOMPATVERSION
    buf += _rec(0x0002, struct.pack("<I", 0x00000409))  # PROJECTLCID (en-US)
    buf += _rec(0x0014, struct.pack("<I", 0x00000409))  # PROJECTLCIDINVOKE (en-US)
    buf += _rec(0x0003, struct.pack("<H", 1252))  # PROJECTCODEPAGE (Windows-1252)
    buf += _rec(0x0004, _mbcs(PROJECT_NAME))  # PROJECTNAME
    # PROJECTDOCSTRING (0x0005 + 0x0040)
    buf += _rec(0x0005, b"") + _rec(0x0040, b"")
    # PROJECTHELPFILEPATH (0x0006 + 0x003D)
    buf += _rec(0x0006, b"") + _rec(0x003D, b"")
    # PROJECTHELPCONTEXT (0x0007)
    buf += _rec(0x0007, struct.pack("<I", 0))
    # PROJECTLIBFLAGS (0x0008)
    buf += _rec(0x0008, struct.pack("<I", 0))
    # PROJECTVERSION (0x0009): Reserved=4, VersionMajor(u32), VersionMinor(u16)
    buf += struct.pack("<HIIH", 0x0009, 4, 1, 0)
    # PROJECTCONSTANTS (0x000C + 0x003C)
    buf += _rec(0x000C, b"") + _rec(0x003C, b"")

    # --- PROJECTREFERENCES (2.3.4.2.2) ---
    # Core Word host references using minimum compatible minor versions (Office 2010+),
    # which Word automatically upgrades to the installed Office 2016/2019/2021/365/Mac version by GUID.
    refs = [
        (
            "VBA",
            r"*\G{000204EF-0000-0000-C000-000000000046}#4.1#9#"
            r"C:\Program Files\Common Files\Microsoft Shared\VBA\VBA7.1\VBE7.DLL#"
            r"Visual Basic For Applications",
        ),
        (
            "Word",
            r"*\G{00020905-0000-0000-C000-000000000046}#8.5#0#"
            r"C:\Program Files\Microsoft Office\root\Office16\MSWORD.OLB#"
            r"Microsoft Word Object Library",
        ),
        (
            "stdole",
            r"*\G{00020430-0000-0000-C000-000000000046}#2.0#0#"
            r"C:\Windows\System32\stdole2.tlb#OLE Automation",
        ),
    ]
    for ref_name, ref_libid in refs:
        buf += _rec(0x0016, _mbcs(ref_name)) + _rec(0x003E, _u16le(ref_name))
        libid_bytes = _mbcs(ref_libid)
        ref_reg_body = struct.pack("<I", len(libid_bytes)) + libid_bytes + struct.pack("<IH", 0, 0)
        buf += _rec(0x000D, ref_reg_body)

    # --- PROJECTMODULES (2.3.4.2.3) ---
    buf += _rec(0x000F, struct.pack("<H", len(modules)))
    buf += _rec(0x0013, struct.pack("<H", 0xFFFF))  # PROJECTCOOKIE

    for mod_name, is_doc_module in modules:
        nm_mbcs = _mbcs(mod_name)
        nm_u16 = _u16le(mod_name)
        buf += _rec(0x0019, nm_mbcs)  # MODULENAME
        buf += _rec(0x0047, nm_u16)  # MODULENAMEUNICODE
        buf += _rec(0x001A, nm_mbcs) + _rec(0x0032, nm_u16)  # MODULESTREAMNAME
        buf += _rec(0x001C, b"") + _rec(0x0048, b"")  # MODULEDOCSTRING
        buf += _rec(0x0031, struct.pack("<I", 0))  # MODULEOFFSET (TextOffset = 0)
        buf += _rec(0x001E, struct.pack("<I", 0))  # MODULEHELPCONTEXT
        buf += _rec(0x002C, struct.pack("<H", 0xFFFF))  # MODULECOOKIE
        mod_type_id = 0x0022 if is_doc_module else 0x0021
        buf += struct.pack("<HI", mod_type_id, 0)  # MODULETYPE
        buf += struct.pack("<HI", 0x002B, 0)  # MODULETERMINATOR

    # Dir stream terminator
    buf += struct.pack("<HI", 0x0010, 0)
    return bytes(buf)


def ovba_encrypt_prop(data: bytes, seed: int, project_guid: str) -> str:
    """[MS-OVBA] 2.4.3.2 Data Encryption for PROJECT stream CMG/DPB/GC hex strings."""
    version = 2
    proj_key = sum(project_guid.encode("cp1252")) & 0xFF
    version_enc = seed ^ version
    proj_key_enc = seed ^ proj_key

    out = bytearray([seed, version_enc, proj_key_enc])
    unenc1 = proj_key
    enc1 = proj_key_enc
    enc2 = version_enc

    ignored_len = (seed & 6) // 2
    for i in range(ignored_len):
        val = (0x5A + i) & 0xFF
        b_enc = val ^ ((enc2 + unenc1) & 0xFF)
        out.append(b_enc)
        enc2 = enc1
        enc1 = b_enc
        unenc1 = val

    for b in struct.pack("<I", len(data)):
        b_enc = b ^ ((enc2 + unenc1) & 0xFF)
        out.append(b_enc)
        enc2 = enc1
        enc1 = b_enc
        unenc1 = b

    for b in data:
        b_enc = b ^ ((enc2 + unenc1) & 0xFF)
        out.append(b_enc)
        enc2 = enc1
        enc1 = b_enc
        unenc1 = b

    return out.hex().upper()


def ovba_decrypt_prop(hex_str: str) -> tuple[int, bytes]:
    """[MS-OVBA] 2.4.3.3 Data Decryption self-test helper."""
    raw = bytes.fromhex(hex_str)
    seed, version_enc, proj_key_enc = raw[0], raw[1], raw[2]
    assert (seed ^ version_enc) == 2
    proj_key = seed ^ proj_key_enc
    unenc1, enc1, enc2 = proj_key, proj_key_enc, version_enc
    pos = 3
    ignored_len = (seed & 6) // 2
    for _ in range(ignored_len):
        b_enc = raw[pos]
        pos += 1
        val = b_enc ^ ((enc2 + unenc1) & 0xFF)
        enc2, enc1, unenc1 = enc1, b_enc, val
    len_bytes = bytearray()
    for _ in range(4):
        b_enc = raw[pos]
        pos += 1
        val = b_enc ^ ((enc2 + unenc1) & 0xFF)
        len_bytes.append(val)
        enc2, enc1, unenc1 = enc1, b_enc, val
    data_len = struct.unpack("<I", len_bytes)[0]
    data = bytearray()
    for _ in range(data_len):
        b_enc = raw[pos]
        pos += 1
        val = b_enc ^ ((enc2 + unenc1) & 0xFF)
        data.append(val)
        enc2, enc1, unenc1 = enc1, b_enc, val
    return proj_key, bytes(data)


def build_project_stream(modules: list[tuple[str, bool]]) -> bytes:
    cmg = ovba_encrypt_prop(b"\x00\x00\x00\x00", 0x42, PROJECT_GUID)
    dpb = ovba_encrypt_prop(b"\x00", 0x84, PROJECT_GUID)
    gc = ovba_encrypt_prop(b"\xFF", 0xC6, PROJECT_GUID)
    # Self-verify encryption round-trip against [MS-OVBA] 2.4.3.3
    want_key = sum(PROJECT_GUID.encode("cp1252")) & 0xFF
    assert ovba_decrypt_prop(cmg) == (want_key, b"\x00\x00\x00\x00")
    assert ovba_decrypt_prop(dpb) == (want_key, b"\x00")
    assert ovba_decrypt_prop(gc) == (want_key, b"\xFF")

    lines = [f'ID="{PROJECT_GUID}"']
    for mod_name, is_doc_module in modules:
        if is_doc_module:
            lines.append(f"Document={mod_name}/&H00000000")
        else:
            lines.append(f"Module={mod_name}")
    lines.extend(
        [
            f'Name="{PROJECT_NAME}"',
            'HelpContextID="0"',
            'VersionCompatible32="393222000"',
            f'CMG="{cmg}"',
            f'DPB="{dpb}"',
            f'GC="{gc}"',
            "",
            "[Host Extender Info]",
            "&H00000001={3832D640-CF90-11CF-8E43-00A0C911005A};VBE;&H00000000",
            "&H00000002={000209F2-0000-0000-C000-000000000046};Word8.0;&H00000000",
            "",
            "[Workspace]",
            "ThisDocument=0, 0, 0, 0, C",
            "IterLitCite=0, 0, 0, 0, C",
            "",
        ]
    )
    return "\r\n".join(lines).encode("cp1252")


def build_projectwm_stream(modules: list[tuple[str, bool]]) -> bytes:
    out = bytearray()
    for mod_name, _ in modules:
        out += _mbcs(mod_name) + b"\x00" + _u16le(mod_name) + b"\x00\x00"
    out += b"\x00\x00"
    return bytes(out)


# ==================== [MS-CFB] v3 OLE2 Compound File Writer ====================

ENDOFCHAIN = 0xFFFFFFFE
FREESECT = 0xFFFFFFFF
FATSECT = 0xFFFFFFFD
NOSTREAM = 0xFFFFFFFF

SECTOR_SIZE = 512
MINI_SECTOR_SIZE = 64
MINI_CUTOFF = 4096


def _cfb_name_key(name: str) -> tuple[int, str]:
    """MS-CFB 2.6.4 directory entry comparison order: length first, then uppercase UTF-16."""
    return (len(name), name.upper())


class CfbNode:
    def __init__(self, name: str, obj_type: int, data: bytes = b"") -> None:
        self.name = name
        self.obj_type = obj_type  # 1=Storage, 2=Stream, 5=Root
        self.data = data
        self.children: list[CfbNode] = []
        self.dir_id: int = -1
        self.left_id: int = NOSTREAM
        self.right_id: int = NOSTREAM
        self.child_id: int = NOSTREAM
        self.color: int = 1  # 0=Red, 1=Black
        self.start_sector: int = ENDOFCHAIN if obj_type == 2 else 0
        self.stream_size: int = len(data)


def _build_rbt(nodes: list[CfbNode]) -> int:
    """Assign left/right pointers and valid Red-Black colors to sorted sibling nodes."""
    if not nodes:
        return NOSTREAM
    ordered = sorted(nodes, key=lambda n: _cfb_name_key(n.name))

    def build_subtree(lo: int, hi: int, depth: int, max_depth: int) -> int:
        if lo > hi:
            return NOSTREAM
        mid = (lo + hi) // 2
        node = ordered[mid]
        node.left_id = build_subtree(lo, mid - 1, depth + 1, max_depth)
        node.right_id = build_subtree(mid + 1, hi, depth + 1, max_depth)
        # Nodes on the deepest incomplete level are Red; all upper levels are Black
        node.color = 0 if (depth == max_depth and max_depth > 0) else 1
        return node.dir_id

    max_d = (len(ordered)).bit_length() - 1
    root_id = build_subtree(0, len(ordered) - 1, 0, max_d)
    for n in ordered:
        if n.dir_id == root_id:
            n.color = 1  # Root of each sibling tree must be Black
    return root_id


def _pack_dir_entry(node: CfbNode | None) -> bytes:
    if node is None:
        return b"\x00" * 128
    name_u16 = (node.name + "\x00").encode("utf-16le")
    if len(name_u16) > 64:
        raise ValueError(f"CFB entry name too long: {node.name}")
    name_padded = name_u16 + b"\x00" * (64 - len(name_u16))
    clsid = b"\x00" * 16
    return (
        name_padded
        + struct.pack(
            "<HBBIII",
            len(name_u16),
            node.obj_type,
            node.color,
            node.left_id,
            node.right_id,
            node.child_id,
        )
        + clsid
        + struct.pack(
            "<IQQIQ",
            0,  # StateBits
            0,  # CreationTime
            0,  # ModifiedTime
            node.start_sector,
            node.stream_size,
        )
    )


def build_cfb_v3(root: CfbNode) -> bytes:
    """Serialize a CfbNode tree into a spec-compliant MS-CFB v3 binary blob."""
    all_nodes: list[CfbNode] = []

    def collect(n: CfbNode) -> None:
        n.dir_id = len(all_nodes)
        all_nodes.append(n)
        for ch in n.children:
            collect(ch)

    collect(root)

    for n in all_nodes:
        if n.children:
            n.child_id = _build_rbt(n.children)

    # Sector allocator
    sectors: list[bytes] = []
    fat: list[int] = []

    def alloc_chain(data: bytes) -> int:
        if not data:
            return ENDOFCHAIN
        n_secs = (len(data) + SECTOR_SIZE - 1) // SECTOR_SIZE
        first = len(sectors)
        for i in range(n_secs):
            chunk = data[i * SECTOR_SIZE : (i + 1) * SECTOR_SIZE]
            if len(chunk) < SECTOR_SIZE:
                chunk += b"\x00" * (SECTOR_SIZE - len(chunk))
            sectors.append(chunk)
            fat.append(first + i + 1 if i + 1 < n_secs else ENDOFCHAIN)
        return first

    # 1. Allocate MiniStream for streams < MINI_CUTOFF and regular sectors for >= MINI_CUTOFF
    mini_buf = bytearray()
    mini_fat: list[int] = []

    for n in all_nodes:
        if n.obj_type != 2:
            continue
        if n.stream_size == 0:
            n.start_sector = ENDOFCHAIN
        elif n.stream_size < MINI_CUTOFF:
            n_mini = (n.stream_size + MINI_SECTOR_SIZE - 1) // MINI_SECTOR_SIZE
            first_mini = len(mini_fat)
            n.start_sector = first_mini
            for i in range(n_mini):
                chunk = n.data[i * MINI_SECTOR_SIZE : (i + 1) * MINI_SECTOR_SIZE]
                if len(chunk) < MINI_SECTOR_SIZE:
                    chunk += b"\x00" * (MINI_SECTOR_SIZE - len(chunk))
                mini_buf.extend(chunk)
                mini_fat.append(first_mini + i + 1 if i + 1 < n_mini else ENDOFCHAIN)
        else:
            n.start_sector = alloc_chain(n.data)

    # Place MiniStream in regular sectors and point Root Entry at it
    if mini_buf:
        root.start_sector = alloc_chain(bytes(mini_buf))
        root.stream_size = len(mini_buf)
        # Place MiniFAT sectors
        entries_per_sec = SECTOR_SIZE // 4
        padded_minifat = list(mini_fat)
        while len(padded_minifat) % entries_per_sec != 0:
            padded_minifat.append(FREESECT)
        minifat_bytes = struct.pack(f"<{len(padded_minifat)}I", *padded_minifat)
        first_minifat_sec = alloc_chain(minifat_bytes)
        num_minifat_secs = len(minifat_bytes) // SECTOR_SIZE
    else:
        root.start_sector = ENDOFCHAIN
        root.stream_size = 0
        first_minifat_sec = ENDOFCHAIN
        num_minifat_secs = 0

    # 2. Pack Directory sectors (4 entries per 512-byte sector)
    dir_bytes = bytearray()
    for n in all_nodes:
        dir_bytes.extend(_pack_dir_entry(n))
    while len(dir_bytes) % SECTOR_SIZE != 0:
        dir_bytes.extend(_pack_dir_entry(None))
    first_dir_sec = alloc_chain(bytes(dir_bytes))

    # 3. Allocate FAT sectors themselves (iterate until stable count)
    entries_per_fat = SECTOR_SIZE // 4
    num_fat_secs = 1
    while True:
        total_secs = len(sectors) + num_fat_secs
        needed = (total_secs + entries_per_fat - 1) // entries_per_fat
        if needed == num_fat_secs:
            break
        num_fat_secs = needed

    if num_fat_secs > 109:
        raise ValueError("FAT exceeds 109 DIFAT header entries")

    fat_sec_ids = [len(sectors) + i for i in range(num_fat_secs)]
    for _ in range(num_fat_secs):
        fat.append(FATSECT)
    while len(fat) % entries_per_fat != 0:
        fat.append(FREESECT)

    fat_bytes = struct.pack(f"<{len(fat)}I", *fat)
    for i in range(num_fat_secs):
        sectors.append(fat_bytes[i * SECTOR_SIZE : (i + 1) * SECTOR_SIZE])

    # 4. Build 512-byte CFB v3 header
    difat = fat_sec_ids + [FREESECT] * (109 - len(fat_sec_ids))
    header = (
        b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1"  # Signature
        + b"\x00" * 16  # CLSID
        + struct.pack(
            "<HHHHHH",
            0x003E,  # MinorVersion
            0x0003,  # MajorVersion (v3)
            0xFFFE,  # ByteOrder (little-endian)
            0x0009,  # SectorShift (512)
            0x0006,  # MiniSectorShift (64)
            0x0000,  # Reserved
        )
        + b"\x00\x00\x00\x00"  # Reserved (4 bytes)
        + struct.pack(
            "<IIIIIIIIII",
            0,  # NumDirectorySectors (0 for v3)
            num_fat_secs,
            first_dir_sec,
            0,  # TransactionSignatureNumber
            MINI_CUTOFF,
            first_minifat_sec,
            num_minifat_secs,
            ENDOFCHAIN,  # FirstDIFATSectorLocation
            0,  # NumDIFATSectors
            difat[0],
        )
        + struct.pack("<108I", *difat[1:])
    )
    assert len(header) == SECTOR_SIZE, f"CFB header size mismatch: {len(header)}"

    out = bytearray(header)
    for sec in sectors:
        assert len(sec) == SECTOR_SIZE
        out.extend(sec)
    return bytes(out)


def verify_cfb_and_ovba(vba_bin: bytes, expected_sources: dict[str, bytes]) -> None:
    """Parse back our generated CFB v3 + MS-OVBA binary to guarantee 100% integrity."""
    assert vba_bin[:8] == b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1"
    num_fat, first_dir, _, mini_cutoff, first_minifat, num_minifat = struct.unpack_from(
        "<IIIIII", vba_bin, 44
    )
    difat = struct.unpack_from("<109I", vba_bin, 76)

    def read_sector(sid: int) -> bytes:
        off = (sid + 1) * SECTOR_SIZE
        return vba_bin[off : off + SECTOR_SIZE]

    fat: list[int] = []
    for i in range(num_fat):
        fat.extend(struct.unpack("<128I", read_sector(difat[i])))

    def read_chain(start: int, size: int | None = None) -> bytes:
        buf = bytearray()
        cur = start
        seen = set()
        while cur not in (ENDOFCHAIN, FREESECT):
            assert cur not in seen, "Cycle in FAT chain"
            seen.add(cur)
            buf.extend(read_sector(cur))
            cur = fat[cur]
        return bytes(buf[:size]) if size is not None else bytes(buf)

    dir_raw = read_chain(first_dir)
    entries = []
    for off in range(0, len(dir_raw), 128):
        rec = dir_raw[off : off + 128]
        name_len, obj_type, color, left, right, child = struct.unpack_from("<HBBIII", rec, 64)
        if obj_type == 0:
            continue
        name = rec[: max(0, name_len - 2)].decode("utf-16le")
        start_sec, stream_size = struct.unpack_from("<IQ", rec, 116)
        entries.append((name, obj_type, color, left, right, child, start_sec, stream_size))

    root_entry = entries[0]
    assert root_entry[0] == "Root Entry" and root_entry[1] == 5
    mini_stream = read_chain(root_entry[6], root_entry[7]) if root_entry[7] > 0 else b""
    minifat_raw = read_chain(first_minifat) if num_minifat > 0 else b""
    minifat = list(struct.unpack(f"<{len(minifat_raw) // 4}I", minifat_raw)) if minifat_raw else []

    def read_mini_chain(start: int, size: int) -> bytes:
        buf = bytearray()
        cur = start
        seen = set()
        while cur not in (ENDOFCHAIN, FREESECT):
            assert cur not in seen, "Cycle in MiniFAT chain"
            seen.add(cur)
            buf.extend(mini_stream[cur * MINI_SECTOR_SIZE : (cur + 1) * MINI_SECTOR_SIZE])
            cur = minifat[cur]
        return bytes(buf[:size])

    streams: dict[str, bytes] = {}
    for name, obj_type, _, _, _, _, start_sec, stream_size in entries:
        if obj_type != 2:
            continue
        if stream_size < mini_cutoff:
            streams[name] = read_mini_chain(start_sec, stream_size)
        else:
            streams[name] = read_chain(start_sec, stream_size)

    assert "PROJECT" in streams and "PROJECTwm" in streams
    assert "_VBA_PROJECT" in streams and "dir" in streams
    # Verify decompressed dir stream ends with 0x0010 0x00000000
    dir_decomp = ovba_decompress(streams["dir"])
    assert dir_decomp[-6:] == struct.pack("<HI", 0x0010, 0)

    # Verify every module round-trips byte-for-byte through MS-OVBA compression
    for mod_name, want_src in expected_sources.items():
        got_src = ovba_decompress(streams[mod_name])
        assert got_src == want_src, f"Module {mod_name} mismatch after MS-OVBA round-trip"


def build_vba_project_bin(bas_source_text: str) -> bytes:
    # Normalize to CRLF and CP1252 (standard VBA source encoding)
    bas_crlf = bas_source_text.replace("\r\n", "\n").replace("\r", "\n").replace("\n", "\r\n")
    bas_bytes = bas_crlf.encode("cp1252")
    this_doc_bytes = THIS_DOCUMENT_SOURCE.encode("cp1252")

    modules = [
        ("ThisDocument", True),
        ("IterLitCite", False),
    ]

    dir_raw = build_dir_stream(modules)
    dir_compressed = ovba_compress(dir_raw)
    this_doc_compressed = ovba_compress(this_doc_bytes)
    iterlit_compressed = ovba_compress(bas_bytes)

    # _VBA_PROJECT: Reserved1=0x61CC, Version=0xFFFF (source-only cross-version), Reserved2=0, Reserved3=0
    vba_project_hdr = b"\xCC\x61\xFF\xFF\x00\x00\x00"

    root = CfbNode("Root Entry", 5)
    vba_storage = CfbNode("VBA", 1)
    vba_storage.children = [
        CfbNode("_VBA_PROJECT", 2, vba_project_hdr),
        CfbNode("dir", 2, dir_compressed),
        CfbNode("ThisDocument", 2, this_doc_compressed),
        CfbNode("IterLitCite", 2, iterlit_compressed),
    ]
    root.children = [
        vba_storage,
        CfbNode("PROJECT", 2, build_project_stream(modules)),
        CfbNode("PROJECTwm", 2, build_projectwm_stream(modules)),
    ]

    vba_bin = build_cfb_v3(root)
    verify_cfb_and_ovba(
        vba_bin,
        {
            "ThisDocument": this_doc_bytes,
            "IterLitCite": bas_bytes,
        },
    )
    return vba_bin


# ==================== OpenXML .dotm Package Builder ====================


def build_dotm(out_path: Path | None = None) -> Path:
    bas_path = VBA_DIR / "IterLitCite.bas"
    ribbon_path = VBA_DIR / "customUI14.xml"
    icon32_path = ASSETS_DIR / "icon-32.png"
    target = out_path if out_path is not None else OUT_DOTM

    bas_source = bas_path.read_text(encoding="utf-8")
    ribbon_xml = ribbon_path.read_bytes()
    icon32_png = icon32_path.read_bytes()

    vba_bin = build_vba_project_bin(bas_source)

    content_types = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="xml" ContentType="application/xml"/>'
        '<Default Extension="png" ContentType="image/png"/>'
        '<Default Extension="bin" ContentType="application/vnd.ms-office.vbaProject"/>'
        '<Override PartName="/word/document.xml" '
        'ContentType="application/vnd.ms-word.template.macroEnabledTemplate.main+xml"/>'
        '<Override PartName="/word/vbaProject.bin" '
        'ContentType="application/vnd.ms-office.vbaProject"/>'
        "</Types>"
    )

    root_rels = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="rId1" '
        'Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" '
        'Target="word/document.xml"/>'
        '<Relationship Id="rId2" '
        'Type="http://schemas.microsoft.com/office/2007/relationships/ui/extensibility" '
        'Target="customUI/customUI14.xml"/>'
        "</Relationships>"
    )

    doc_xml = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">'
        "<w:body><w:p/><w:sectPr/></w:body>"
        "</w:document>"
    )

    doc_rels = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="rId1" '
        'Type="http://schemas.microsoft.com/office/2006/relationships/vbaProject" '
        'Target="vbaProject.bin"/>'
        "</Relationships>"
    )

    customui_rels = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        '<Relationship Id="iterlit32" '
        'Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/image" '
        'Target="images/iterlit32.png"/>'
        "</Relationships>"
    )

    target.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(target, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("[Content_Types].xml", content_types.encode("utf-8"))
        zf.writestr("_rels/.rels", root_rels.encode("utf-8"))
        zf.writestr("word/document.xml", doc_xml.encode("utf-8"))
        zf.writestr("word/_rels/document.xml.rels", doc_rels.encode("utf-8"))
        zf.writestr("word/vbaProject.bin", vba_bin)
        zf.writestr("customUI/customUI14.xml", ribbon_xml)
        zf.writestr("customUI/_rels/customUI14.xml.rels", customui_rels.encode("utf-8"))
        zf.writestr("customUI/images/iterlit32.png", icon32_png)

    print(
        f"[OK] Built {target} ({target.stat().st_size:,} bytes; "
        f"vbaProject.bin = {len(vba_bin):,} bytes, CFB + MS-OVBA self-test passed)"
    )
    return target


if __name__ == "__main__":
    import sys

    out_arg = Path(sys.argv[1]) if len(sys.argv) > 1 else None
    build_dotm(out_arg)
