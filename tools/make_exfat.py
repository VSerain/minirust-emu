#!/usr/bin/env python3
"""Builds a raw SD card image holding a folder as an exFAT volume, for the emulator.

usage: make_exfat.py DIR IMAGE [SIZE_MIB] [mixed|chain|contiguous] [full]

The emulator inserts it with the REPL command `sdraw IMAGE`. Enough of exFAT for a reader:
MBR (one partition of type 0x07 at sector 2048), boot sector, FAT, allocation bitmap,
up-case table entry, then directories made of entry sets (file 0x85, stream 0xC0, names
0xC1). Files alternate between the two layouts a real card holds: every other file and
folder is written in one piece without a FAT chain (NoFatChain), the others with one;
`chain` or `contiguous` forces one layout for all. `full` pads every folder but the root
with deleted entries up to the end of its cluster: no end-of-directory entry is left, as in
a folder whose clusters are full, so a reader must stop at the folder's length.
Checksums are filled in, so the image also opens on a PC (`sudo mount -o loop,offset=1M`).
"""
import os
import struct
import sys

SECTOR = 512
PART_START = 2048
CLUSTER_SHIFT = 6  # 32 KiB clusters
CLUSTER = SECTOR << CLUSTER_SHIFT
FAT_OFFSET = 128
END = 0xFFFFFFFF


def entry_checksum(entries):
    total = 0
    for i, b in enumerate(entries):
        if i in (2, 3):
            continue
        total = ((total >> 1) | ((total & 1) << 15)) + b & 0xFFFF
    return total


def boot_checksum(sectors):
    total = 0
    for i, b in enumerate(sectors):
        if i in (106, 107, 112):
            continue
        total = ((total >> 1) | ((total & 1) << 31)) + b & 0xFFFFFFFF
    return total


class Volume:
    def __init__(self, sectors):
        self.sectors = sectors
        self.fat_length = ((sectors >> CLUSTER_SHIFT) * 4 + SECTOR - 1) // SECTOR
        self.heap = (FAT_OFFSET + self.fat_length + (1 << CLUSTER_SHIFT) - 1) & ~((1 << CLUSTER_SHIFT) - 1)
        self.count = (sectors - self.heap) >> CLUSTER_SHIFT
        self.fat = {0: 0xFFFFFFF8, 1: END}
        self.data = {}
        self.next = 2
        self.toggle = False
        self.layout = 'mixed'
        self.full = False

    def allocate(self, payload, chain):
        """Stores `payload` from a new cluster; returns (first cluster, no_fat_chain)."""
        clusters = max(1, (len(payload) + CLUSTER - 1) // CLUSTER)
        first = self.next
        self.next += clusters
        for i in range(clusters):
            # A NoFatChain file leaves its FAT entries at zero, as Windows does.
            if chain:
                self.fat[first + i] = first + i + 1 if i + 1 < clusters else END
            self.data[first + i] = payload[i * CLUSTER:(i + 1) * CLUSTER]
        return first, not chain

    def entry_set(self, name, directory, first, size, contiguous):
        units = name.encode('utf-16-le')
        names = (len(name) + 14) // 15
        flags = (0x01 if first else 0) | (0x02 if contiguous else 0)
        stream = struct.pack('<BBBBHHQIIQ', 0xC0, flags, 0, len(name), 0, 0, size, 0, first, size)
        parts = [stream]
        for i in range(names):
            chunk = units[i * 30:(i + 1) * 30].ljust(30, b'\0')
            parts.append(struct.pack('<BB', 0xC1, 0) + chunk)
        attributes = 0x10 if directory else 0x20
        file = struct.pack('<BBHH', 0x85, len(parts), 0, attributes) + bytes(26)
        raw = bytearray(file + b''.join(parts))
        struct.pack_into('<H', raw, 2, entry_checksum(raw))
        return bytes(raw)

    def directory(self, path):
        """Entry sets of a folder's content; its subfolders and files are written on the way."""
        body = b''
        for name in sorted(os.listdir(path)):
            full = os.path.join(path, name)
            self.toggle = {'chain': True, 'contiguous': False}.get(self.layout, not self.toggle)
            if os.path.isdir(full):
                content = self.directory(full)
                if self.full:
                    # Deleted file entries (0x05) up to the end of the cluster.
                    padding = -len(content) % CLUSTER or (CLUSTER if not content else 0)
                    content += (b'\x05' + bytes(31)) * (padding // 32)
                first, contiguous = self.allocate(content, chain=self.toggle)
                body += self.entry_set(name, True, first, max(1, -(-len(content) // CLUSTER)) * CLUSTER, contiguous)
            elif os.path.getsize(full) == 0:
                # An empty file owns no cluster: first cluster 0, as exFAT writes it.
                body += self.entry_set(name, False, 0, 0, False)
            else:
                content = open(full, 'rb').read()
                first, contiguous = self.allocate(content, chain=self.toggle)
                body += self.entry_set(name, False, first, len(content), contiguous)
        return body

    def build(self, folder):
        bitmap_cluster = self.next
        bitmap_bytes = (self.count + 7) // 8
        self.next += max(1, (bitmap_bytes + CLUSTER - 1) // CLUSTER)
        upcase = b''.join(struct.pack('<H', c - 32 if 97 <= c <= 122 else c) for c in range(128))
        upcase_cluster, _ = self.allocate(upcase, chain=True)
        root_cluster = self.next
        self.next += 1
        self.fat[root_cluster] = END
        entries = self.directory(folder)
        label = struct.pack('<BB', 0x83, 4) + 'ECHO'.encode('utf-16-le').ljust(22, b'\0') + bytes(8)
        bitmap = struct.pack('<BBIIIQ', 0x81, 0, 0, 0, 0, 0)[:20] + struct.pack('<IQ', bitmap_cluster, bitmap_bytes)
        up = struct.pack('<BBHI', 0x82, 0, 0, 0) + bytes(12) + struct.pack('<IQ', upcase_cluster, len(upcase))
        root = label + bitmap + up + entries
        assert len(root) <= CLUSTER, 'root folder larger than one cluster'
        self.data[root_cluster] = root
        used = bytearray(bitmap_bytes)
        for c in range(2, self.next):
            used[(c - 2) // 8] |= 1 << ((c - 2) % 8)
        for i in range(0, len(used), CLUSTER):
            self.data[bitmap_cluster + i // CLUSTER] = bytes(used[i:i + CLUSTER])
            self.fat[bitmap_cluster + i // CLUSTER] = bitmap_cluster + i // CLUSTER + 1
        self.fat[bitmap_cluster + (len(used) - 1) // CLUSTER] = END
        return root_cluster

    def boot_region(self, root_cluster):
        vbr = bytearray(SECTOR)
        vbr[0:3] = b'\xEB\x76\x90'
        vbr[3:11] = b'EXFAT   '
        struct.pack_into('<QQIIIIIIHHBBBB', vbr, 64, PART_START, self.sectors, FAT_OFFSET, self.fat_length,
                         self.heap, self.count, root_cluster, 0x1234ABCD, 0x0100, 0, 9, CLUSTER_SHIFT, 1, 0x80)
        vbr[112] = self.next * 100 // self.count
        vbr[510:512] = b'\x55\xAA'
        region = bytearray(vbr)
        for _ in range(8):
            extended = bytearray(SECTOR)
            extended[510:512] = b'\x55\xAA'
            region += extended
        region += bytes(2 * SECTOR)
        checksum = boot_checksum(region)
        region += struct.pack('<I', checksum) * (SECTOR // 4)
        return bytes(region)


def main():
    folder, image = sys.argv[1:3]
    size_mib = int(sys.argv[3]) if len(sys.argv) > 3 else 256
    total = size_mib * 2048
    vol = Volume(total - PART_START)
    vol.layout = sys.argv[4] if len(sys.argv) > 4 else 'mixed'
    vol.full = len(sys.argv) > 5 and sys.argv[5] == 'full'
    root = vol.build(folder)
    with open(image, 'wb') as out:
        out.truncate(total * SECTOR)
        mbr = bytearray(SECTOR)
        struct.pack_into('<B3sB3sII', mbr, 0x1BE, 0, b'\0\0\0', 0x07, b'\0\0\0', PART_START, total - PART_START)
        mbr[510:512] = b'\x55\xAA'
        out.seek(0)
        out.write(mbr)
        boot = vol.boot_region(root)
        for copy in (0, 12):
            out.seek((PART_START + copy) * SECTOR)
            out.write(boot)
        fat = bytearray(vol.fat_length * SECTOR)
        for cluster, value in vol.fat.items():
            struct.pack_into('<I', fat, cluster * 4, value)
        out.seek((PART_START + FAT_OFFSET) * SECTOR)
        out.write(fat)
        for cluster, payload in vol.data.items():
            out.seek((PART_START + vol.heap + ((cluster - 2) << CLUSTER_SHIFT)) * SECTOR)
            out.write(payload)
    print(f'{image}: {size_mib} MiB, {vol.next - 2} clusters used, root at cluster {root}')


if __name__ == '__main__':
    main()
