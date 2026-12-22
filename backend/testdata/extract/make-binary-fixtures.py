#!/usr/bin/env python3
"""Writes sample.xlsb and word95.doc next to this script: the spreadsheet and
the document text of the other fixtures in a binary Excel workbook (BIFF12,
[MS-XLSB]) and in a Word 95 file (Word 6/95 FIB, nFib 0x68, the text in
Windows-1252 right after the FIB, no Table stream, as Word 95 saved them).
Both are made here from scratch (no office suite writes Word 95 any more), so
they hold only what the readers need. Run it again only to change them:

    python3 -I backend/testdata/extract/make-binary-fixtures.py
"""
import os
import struct
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))


# --- xlsb ------------------------------------------------------------------

def record(rid, body=b""):
    out = bytearray()
    if rid < 128:
        out.append(rid)
    else:
        out += bytes([(rid & 0x7F) | 0x80, rid >> 7])
    n = len(body)
    while True:
        b = n & 0x7F
        n >>= 7
        out.append(b | 0x80 if n else b)
        if not n:
            break
    return bytes(out) + body


def wide(text):
    units = text.encode("utf-16-le")
    return struct.pack("<I", len(units) // 2) + units


def book(sheets):
    out = record(131)  # BrtBeginBook
    out += record(153, struct.pack("<II", 0, 0) + wide(""))  # BrtWbProp
    out += record(143)  # BrtBeginBundleShs
    for i, name in enumerate(sheets, 1):
        out += record(156, struct.pack("<II", 0, i) + wide(f"rId{i}") + wide(name))  # BrtBundleSh
    out += record(144)  # BrtEndBundleShs
    out += record(132)  # BrtEndBook
    return out


def sst(strings):
    out = record(159, struct.pack("<II", len(strings), len(strings)))  # BrtBeginSst
    for s in strings:
        out += record(19, b"\x00" + wide(s))  # BrtSSTItem, plain
    out += record(160)  # BrtEndSst
    return out


def sheet(rows, strings):
    out = record(129)  # BrtBeginSheet
    out += record(148, struct.pack("<IIII", 0, len(rows) - 1, 0, 1))  # BrtWsDim
    out += record(145)  # BrtBeginSheetData
    for r, cells in enumerate(rows):
        out += record(0, struct.pack("<I", r) + bytes(13))  # BrtRowHdr
        for c, v in enumerate(cells):
            head = struct.pack("<II", c, 0)
            if isinstance(v, str):
                out += record(7, head + struct.pack("<I", strings.index(v)))  # BrtCellIsst
            else:
                out += record(5, head + struct.pack("<d", v))  # BrtCellReal
    out += record(146)  # BrtEndSheetData
    out += record(130)  # BrtEndSheet
    return out


def xlsb(path):
    budget = [["Item", "Amount"], ["Lawn mower", 4711.0], ["Smörgåsbord", 12.5]]
    suppliers = [["Example Garden Supplies", "Lawn mower"]]
    strings = ["Item", "Amount", "Lawn mower", "Smörgåsbord", "Example Garden Supplies"]
    names = ["Budget 2026", "Suppliers"]
    rel = "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
    types = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">'
        '<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>'
        '<Default Extension="bin" ContentType="application/vnd.ms-excel.sheet.binary.macroEnabled.main"/>'
        '<Override PartName="/xl/worksheets/sheet1.bin" ContentType="application/vnd.ms-excel.worksheet"/>'
        '<Override PartName="/xl/worksheets/sheet2.bin" ContentType="application/vnd.ms-excel.worksheet"/>'
        '<Override PartName="/xl/sharedStrings.bin" ContentType="application/vnd.ms-excel.sharedStrings"/>'
        "</Types>"
    )
    root = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        f'<Relationship Id="rId1" Type="{rel}/officeDocument" Target="xl/workbook.bin"/>'
        "</Relationships>"
    )
    wb_rels = (
        '<?xml version="1.0" encoding="UTF-8" standalone="yes"?>'
        '<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">'
        f'<Relationship Id="rId1" Type="{rel}/worksheet" Target="worksheets/sheet1.bin"/>'
        f'<Relationship Id="rId2" Type="{rel}/worksheet" Target="worksheets/sheet2.bin"/>'
        f'<Relationship Id="rId3" Type="{rel}/sharedStrings" Target="sharedStrings.bin"/>'
        "</Relationships>"
    )
    parts = [
        ("[Content_Types].xml", types.encode()),
        ("_rels/.rels", root.encode()),
        ("xl/workbook.bin", book(names)),
        ("xl/_rels/workbook.bin.rels", wb_rels.encode()),
        ("xl/worksheets/sheet1.bin", sheet(budget, strings)),
        ("xl/worksheets/sheet2.bin", sheet(suppliers, strings)),
        ("xl/sharedStrings.bin", sst(strings)),
    ]
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in parts:
            info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(info, data)


# --- Word 95 ---------------------------------------------------------------

TEXT_AT = 0x300

DOCUMENT = [
    "Quarterly report",
    "The budget for the garden project was approved.",
    "Räksmörgås, crème brûlée and naïve façade: åäö ÅÄÖ é ü ß.",
    "Apples Oranges Pears Plums",
    "Visit the example site for the delivery schedule.",
]


def word_stream():
    text = "".join(p + "\r" for p in DOCUMENT).encode("cp1252")
    w = bytearray(TEXT_AT) + text
    struct.pack_into("<H", w, 0x00, 0xA5DC)  # wIdent
    struct.pack_into("<H", w, 0x02, 0x0068)  # nFib: Word 95
    struct.pack_into("<H", w, 0x06, 0x0409)  # lid
    struct.pack_into("<H", w, 0x0C, 0x0065)  # nFibBack
    struct.pack_into("<I", w, 0x18, TEXT_AT)  # fcMin
    struct.pack_into("<I", w, 0x1C, TEXT_AT + len(text))  # fcMac
    # A stream of at least 4096 bytes lives in regular sectors (no mini stream).
    w += bytes(max(0, 4096 - len(w)))
    struct.pack_into("<I", w, 0x20, len(w))  # cbMac
    struct.pack_into("<I", w, 0x34, len(text))  # ccpText
    return bytes(w)


def cfb(name, data):
    """A compound file with one stream in the root storage: header, one FAT
    sector, one directory sector, then the stream's sectors."""
    sector = 512
    size = len(data)
    data += bytes(-len(data) % sector)
    n = len(data) // sector
    free, end, fat_sect = 0xFFFFFFFF, 0xFFFFFFFE, 0xFFFFFFFD
    # Sector 0: FAT, 1: directory, 2..: the stream.
    fat = [fat_sect, end] + [3 + i for i in range(n - 1)] + [end]
    assert len(fat) <= sector // 4
    fat += [free] * (sector // 4 - len(fat))
    header = bytearray(sector)
    header[0:8] = bytes.fromhex("D0CF11E0A1B11AE1")
    struct.pack_into("<HHHH", header, 0x18, 0x003E, 0x0003, 0xFFFE, 9)  # minor, major 3, byte order, sector shift
    struct.pack_into("<H", header, 0x20, 6)  # mini sector shift
    struct.pack_into("<I", header, 0x2C, 1)  # FAT sectors
    struct.pack_into("<I", header, 0x30, 1)  # first directory sector
    struct.pack_into("<I", header, 0x38, 4096)  # mini stream cutoff
    struct.pack_into("<IIII", header, 0x3C, end, 0, end, 0)  # no mini FAT, no DIFAT sectors
    difat = [0] + [free] * 108
    struct.pack_into("<109I", header, 0x4C, *difat)

    def entry(ename, etype, child, start, size):
        e = bytearray(128)
        units = (ename + "\0").encode("utf-16-le") if ename else b""
        e[0 : len(units)] = units
        struct.pack_into("<H", e, 0x40, len(units))
        e[0x42] = etype
        e[0x43] = 1 if etype else 0  # black
        struct.pack_into("<III", e, 0x44, free, free, child)  # left, right, child
        struct.pack_into("<I", e, 0x74, start)
        struct.pack_into("<Q", e, 0x78, size)
        return bytes(e)

    directory = entry("Root Entry", 5, 1, end, 0) + entry(name, 2, free, 2, size)
    while len(directory) < sector:
        directory += entry("", 0, free, 0, 0)
    return bytes(header) + struct.pack(f"<{sector // 4}I", *fat) + directory + data


def word95(path):
    with open(path, "wb") as f:
        f.write(cfb("WordDocument", word_stream()))


if __name__ == "__main__":
    xlsb(os.path.join(HERE, "sample.xlsb"))
    word95(os.path.join(HERE, "word95.doc"))
