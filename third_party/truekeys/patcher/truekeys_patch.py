#!/usr/bin/env python3
"""truekeys-patch: writes a copy of the user's own game exe with the keyboard & mouse runtime linked in.
The original is only read.

  truekeys_patch.py <path to game.exe> [--out <file>] [--runtime <truekeys_runtime.dll>]
                [--library <input_icons_truekeys.gfx>] [--bindings <truekeys.ini>]

Writes <game>_truekeys.exe next to the original (or --out), and next to it the icon library
(input_icons_truekeys.gfx, always replaced) and the bindings: truekeys.ini, the default when there is
none yet, else the user's file brought up to the new default with the user's changes kept
(ini_upgrade.py; the old file is saved as truekeys.ini.before-<n>). Launch the _truekeys copy in
place of the original.

What it does (from Microsoft's public PE format documentation):
1. Checks the original exe's SHA-256 (the one build the runtime's addresses are for).
2. Adds one section `.tkeys` holding:
   - an entry stub: saves the entry's argument registers, calls `truekeys_start(image base)`, restores
     them and jumps to the original entry point;
   - the runtime DLL laid out at its own RVAs (relocated to the exe's preferred base);
   - a new base-relocation table: the exe's own entries plus the runtime's, so the loader moves our
     code with the image wherever it lands.
3. Points the entry point at the stub and the relocation directory at the new table.

The runtime DLL has no imports and no entry point (it finds Windows functions at run time), so
nothing else in the exe changes.
"""
import argparse, hashlib, os, shutil, struct, sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import ini_upgrade  # noqa: E402  (next to this file)

SUPPORTED_SHA256 = 'e95020b2fa4a721db3df59fdecf75621730ac559d8835252f6c3b658d5a08993'  # the supported build
SECTION_NAME = b'.tkeys'
STUB_SIZE = 0x1000          # the stub's page; the runtime image follows
IMAGE_REL_BASED_DIR64 = 10
IMAGE_REL_BASED_ABSOLUTE = 0


def align(v, a):
    return (v + a - 1) // a * a


class PE:
    def __init__(self, data):
        self.b = bytearray(data)
        self.pe = struct.unpack_from('<I', self.b, 0x3C)[0]
        if self.b[self.pe:self.pe + 4] != b'PE\0\0':
            raise SystemExit('not a PE file')
        self.fh = self.pe + 4
        self.opt = self.pe + 24
        if struct.unpack_from('<H', self.b, self.opt)[0] != 0x20B:
            raise SystemExit('not a 64-bit image')
        self.nsec = struct.unpack_from('<H', self.b, self.fh + 2)[0]
        self.osz = struct.unpack_from('<H', self.b, self.fh + 16)[0]
        self.sec0 = self.opt + self.osz

    def u16(self, o): return struct.unpack_from('<H', self.b, o)[0]
    def u32(self, o): return struct.unpack_from('<I', self.b, o)[0]
    def u64(self, o): return struct.unpack_from('<Q', self.b, o)[0]

    @property
    def image_base(self): return self.u64(self.opt + 24)
    @property
    def entry(self): return self.u32(self.opt + 16)
    @property
    def section_align(self): return self.u32(self.opt + 32)
    @property
    def file_align(self): return self.u32(self.opt + 36)
    @property
    def size_of_image(self): return self.u32(self.opt + 56)

    def dir(self, i):
        return struct.unpack_from('<II', self.b, self.opt + 0x70 + 8 * i)

    def sections(self):
        out = []
        for i in range(self.nsec):
            o = self.sec0 + 40 * i
            name = bytes(self.b[o:o + 8]).rstrip(b'\0')
            vs, va, rs, ro = struct.unpack_from('<IIII', self.b, o + 8)
            out.append((name, va, vs, ro, rs))
        return out

    def rva_off(self, rva):
        for name, va, vs, ro, rs in self.sections():
            if va <= rva < va + max(vs, rs):
                return ro + rva - va
        raise ValueError(f'rva {rva:#x} in no section')


def dll_image(dll):
    """The runtime DLL laid out at its RVAs (bytes), its relocations (RVAs of DIR64 slots), its
    preferred base and its export `truekeys_start` (RVA)."""
    if dll.dir(1)[0]:
        raise SystemExit('the runtime DLL must have no imports')
    img = bytearray(dll.size_of_image)
    img[:dll.u32(dll.opt + 60)] = dll.b[:dll.u32(dll.opt + 60)]
    for name, va, vs, ro, rs in dll.sections():
        img[va:va + min(vs, rs) if vs else rs] = dll.b[ro:ro + (min(vs, rs) if vs else rs)]
    relocs = []
    rva, size = dll.dir(5)
    at, end = rva, rva + size
    while at < end:
        page, blk = struct.unpack_from('<II', img, at)
        if blk < 8:
            break
        for k in range((blk - 8) // 2):
            e = struct.unpack_from('<H', img, at + 8 + 2 * k)[0]
            t, off = e >> 12, e & 0xFFF
            if t == IMAGE_REL_BASED_DIR64:
                relocs.append(page + off)
            elif t != IMAGE_REL_BASED_ABSOLUTE:
                raise SystemExit(f'unsupported relocation type {t}')
        at += blk
    erva, _ = dll.dir(0)
    n, funcs, names, ords = struct.unpack_from('<IIII', img, erva + 0x18)
    start = None
    for i in range(n):
        nrva = struct.unpack_from('<I', img, names + 4 * i)[0]
        nm = bytes(img[nrva:img.index(b'\0', nrva)])
        if nm == b'truekeys_start':
            ordinal = struct.unpack_from('<H', img, ords + 2 * i)[0]
            start = struct.unpack_from('<I', img, funcs + 4 * ordinal)[0]
    if start is None:
        raise SystemExit('the runtime DLL exports no truekeys_start')
    return img, relocs, dll.image_base, start


def export_rva(img, dll, name):
    erva, _ = dll.dir(0)
    n, funcs, names, ords = struct.unpack_from('<IIII', img, erva + 0x18)
    for i in range(n):
        nrva = struct.unpack_from('<I', img, names + 4 * i)[0]
        if bytes(img[nrva:img.index(b'\0', nrva)]) == name:
            return struct.unpack_from('<I', img, funcs + 4 * struct.unpack_from('<H', img, ords + 2 * i)[0])[0]
    return None


def reloc_blocks(slots):
    """DIR64 relocation blocks for the image RVAs `slots`."""
    out = bytearray()
    pages = {}
    for s in sorted(slots):
        pages.setdefault(s & ~0xFFF, []).append(s & 0xFFF)
    for page, offs in sorted(pages.items()):
        entries = [(IMAGE_REL_BASED_DIR64 << 12) | o for o in offs]
        if len(entries) % 2:
            entries.append(0)  # padding entry (type ABSOLUTE)
        out += struct.pack('<II', page, 8 + 2 * len(entries)) + b''.join(struct.pack('<H', e) for e in entries)
    return out


def stub(stub_rva, start_rva, entry_rva):
    """The entry stub: keep rcx/rdx/r8/r9, call truekeys_start(image base), jump to the real entry."""
    code = bytearray()
    code += bytes([0x51, 0x52, 0x41, 0x50, 0x41, 0x51])        # push rcx, rdx, r8, r9
    code += bytes([0x48, 0x83, 0xEC, 0x28])                    # sub rsp, 0x28 (shadow + align)
    # lea rcx, [rip + disp32] -> image base (RVA 0)
    here = stub_rva + len(code) + 7
    code += bytes([0x48, 0x8D, 0x0D]) + struct.pack('<i', 0 - here)
    # call rel32 truekeys_start
    here = stub_rva + len(code) + 5
    code += bytes([0xE8]) + struct.pack('<i', start_rva - here)
    code += bytes([0x48, 0x83, 0xC4, 0x28])                    # add rsp, 0x28
    code += bytes([0x41, 0x59, 0x41, 0x58, 0x5A, 0x59])        # pop r9, r8, rdx, rcx
    here = stub_rva + len(code) + 5
    code += bytes([0xE9]) + struct.pack('<i', entry_rva - here)  # jmp original entry
    return code


def main():
    # Files come from a source checkout (build folders) or a release download (next to patcher/).
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

    def find(*parts_list):
        paths = [os.path.join(root, *parts) for parts in parts_list]
        return next((p for p in paths if os.path.exists(p)), paths[0])

    ap = argparse.ArgumentParser(description='Links the keyboard & mouse runtime into a copy of the game exe.')
    ap.add_argument('exe', help="the game's exe (only read)")
    ap.add_argument('--out', help='the copy to write (default: <exe name>_truekeys.exe next to it)')
    ap.add_argument('--runtime', default=find(('target', 'x86_64-pc-windows-msvc', 'release', 'truekeys_runtime.dll'), ('truekeys_runtime.dll',)))
    ap.add_argument('--library', default=find(('out', 'input_icons_truekeys.gfx'), ('input_icons_truekeys.gfx',)))
    ap.add_argument('--bindings', default=find(('config', 'truekeys.ini'), ('truekeys.ini',)))
    ap.add_argument('--previous', default=find(('config', 'previous'), ('previous',)),
                    help='earlier default bindings (to tell your changes from old defaults)')
    a = ap.parse_args()
    src = os.path.abspath(a.exe)
    game_dir = os.path.dirname(src)
    stem, ext = os.path.splitext(os.path.basename(src))
    out = os.path.abspath(a.out) if a.out else os.path.join(game_dir, f'{stem}_truekeys{ext or ".exe"}')
    if os.path.normcase(out) == os.path.normcase(src):
        raise SystemExit('refusing to overwrite the original exe')
    dll_path = a.runtime
    for path, what in ((dll_path, 'the runtime (cargo build --release)'), (a.library, 'the icon library (tools/build_icon_library.py)')):
        if not os.path.exists(path):
            raise SystemExit(f'{path} missing: build {what} first')
    data = open(src, 'rb').read()
    digest = hashlib.sha256(data).hexdigest()
    if digest != SUPPORTED_SHA256:
        raise SystemExit(f'{src}: not the supported build (sha256 {digest})')
    exe = PE(data)
    if any(n == SECTION_NAME for n, *_ in exe.sections()):
        raise SystemExit('already patched')
    if exe.dir(4)[0]:
        raise SystemExit('the exe is signed; refusing')
    dll = PE(open(dll_path, 'rb').read())
    img, slots, dll_base, start = dll_image(dll)

    # Section layout (RVAs relative to the image).
    sec_rva = align(max(va + vs for _, va, vs, _, _ in exe.sections()), exe.section_align)
    dll_rva = sec_rva + STUB_SIZE             # runtime RVA r lands at dll_rva + r
    shift = exe.image_base + dll_rva - dll_base
    for s in slots:
        v = struct.unpack_from('<Q', img, s)[0]
        struct.pack_into('<Q', img, s, (v + shift) & 0xFFFFFFFFFFFFFFFF)
    our_slots = [dll_rva + s for s in slots]
    # The game's import directory as the original header has it (hosts may hide it at run time).
    slot = export_rva(img, dll, b'TRUEKEYS_IMPORT_DIR')
    if slot is None:
        raise SystemExit('the runtime DLL exports no TRUEKEYS_IMPORT_DIR')
    struct.pack_into('<II', img, slot, *exe.dir(1))

    old_rva, old_size = exe.dir(5)
    old_relocs = bytes(exe.b[exe.rva_off(old_rva):exe.rva_off(old_rva) + old_size])
    new_relocs = old_relocs + reloc_blocks(our_slots)
    reloc_rva = align(dll_rva + len(img), 16)

    body = bytearray(reloc_rva - sec_rva + len(new_relocs))
    orig_entry = exe.entry
    code = stub(sec_rva, dll_rva + start, orig_entry)
    body[:len(code)] = code
    body[STUB_SIZE:STUB_SIZE + len(img)] = img
    body[reloc_rva - sec_rva:] = new_relocs

    # Header for the new section.
    hdr = exe.sec0 + 40 * exe.nsec
    first_raw = min(ro for *_, ro, rs in exe.sections() if rs)
    if hdr + 40 > first_raw:
        raise SystemExit('no room for another section header')
    raw_off = align(len(exe.b), exe.file_align)
    raw_size = align(len(body), exe.file_align)
    virt_size = len(body)
    chars = 0x20 | 0x40 | 0x20000000 | 0x40000000 | 0x80000000   # code, data, exec, read, write
    struct.pack_into('<8sIIIIIIHHI', exe.b, hdr, SECTION_NAME.ljust(8, b'\0'), virt_size, sec_rva, raw_size, raw_off, 0, 0, 0, 0, chars)
    struct.pack_into('<H', exe.b, exe.fh + 2, exe.nsec + 1)
    struct.pack_into('<I', exe.b, exe.opt + 56, align(sec_rva + virt_size, exe.section_align))   # SizeOfImage
    struct.pack_into('<I', exe.b, exe.opt + 16, sec_rva)                                         # entry -> stub
    struct.pack_into('<II', exe.b, exe.opt + 0x70 + 8 * 5, reloc_rva, len(new_relocs))           # relocations
    struct.pack_into('<I', exe.b, exe.opt + 64, 0)                                               # checksum
    exe.b.extend(b'\0' * (raw_off - len(exe.b)))
    exe.b.extend(body)
    exe.b.extend(b'\0' * (raw_off + raw_size - len(exe.b)))

    tmp = out + '.tmp'
    open(tmp, 'wb').write(exe.b)
    os.replace(tmp, out)
    print(f'{out}: runtime linked at rva {dll_rva:#x} ({len(img)} bytes, {len(slots)} relocations), '
          f'entry stub at {sec_rva:#x} -> truekeys_start {dll_rva + start:#x}, original entry {orig_entry:#x}')
    shutil.copyfile(a.library, os.path.join(game_dir, 'input_icons_truekeys.gfx'))
    ini = os.path.join(game_dir, 'truekeys.ini')
    if not os.path.exists(ini):
        shutil.copyfile(a.bindings, ini)
        print(f'{ini}: default bindings written')
    else:
        ini_upgrade.upgrade(ini, open(a.bindings, encoding='utf-8').read(), a.previous)


if __name__ == '__main__':
    main()
