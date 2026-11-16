"""用 capstone 直接反汇编 E3D 的 `Core3D.dll`，绕开 IDA 的完整自动分析。

`Core3D.dll`（14.5 MB、PE32、`ImageBase = 0x10000000`）在 idalib 里跑完整自动分析会超过 300 s 超时，
而 `--skip-initial-auto-analysis` 加载后又没有交叉引用。这个脚本只做「给地址 → 打指令」，够回答
「这个常量是多少」「这段判定怎么写的」这类问题。

GitHub #48 就是靠它拿到 `DB_RoutingBranch::setMitrePlanes`（`0x107368a0`）那两道门的。

用法：

```text
py -3 scripts/disasm_core3d.py 0x107368a0            # 从入口打 40 条
py -3 scripts/disasm_core3d.py 0x107368a0 --count 80
py -3 scripts/disasm_core3d.py --find-str " DRNS "   # 找串并列出引用它的 push
py -3 scripts/disasm_core3d.py --sym gm_CreateCombination   # 找修饰名
```

`--dll` 默认取 `D:\\work\\plant-code\\old\\e3d31-runtime\\Core3D.dll`。
"""

from __future__ import annotations

import argparse
import struct
from pathlib import Path

from capstone import CS_ARCH_X86, CS_MODE_32, Cs

DEFAULT_DLL = Path(r'D:\work\plant-code\old\e3d31-runtime\Core3D.dll')


class Image:
    """最小 PE32 读法：段表、RVA ↔ 文件偏移、按地址反汇编。"""

    def __init__(self, path: Path) -> None:
        self.path = path
        self.data = path.read_bytes()
        data = self.data
        pe = struct.unpack('<I', data[0x3C:0x40])[0]
        self.machine = struct.unpack('<H', data[pe + 4:pe + 6])[0]
        nsect = struct.unpack('<H', data[pe + 6:pe + 8])[0]
        size_opt = struct.unpack('<H', data[pe + 20:pe + 22])[0]
        opt = pe + 24
        self.image_base = struct.unpack('<I', data[opt + 28:opt + 32])[0]
        sect = opt + size_opt
        self.sections = []
        for i in range(nsect):
            s = sect + i * 40
            name = data[s:s + 8].rstrip(b'\0').decode('ascii', 'replace')
            vsize, vaddr, rsize, raddr = struct.unpack('<IIII', data[s + 8:s + 24])
            self.sections.append((name, vaddr, vsize, raddr, rsize))

    @property
    def is_pe32(self) -> bool:
        return self.machine == 0x14C

    def rva_to_off(self, rva: int) -> int | None:
        for _name, vaddr, vsize, raddr, rsize in self.sections:
            if vaddr <= rva < vaddr + max(vsize, rsize):
                return raddr + (rva - vaddr)
        return None

    def off_to_rva(self, off: int) -> int | None:
        for _name, vaddr, _vsize, raddr, rsize in self.sections:
            if raddr <= off < raddr + rsize:
                return vaddr + (off - raddr)
        return None

    def text(self) -> tuple[int, int]:
        """`.text` 的（文件偏移, 长度）。"""
        for name, _vaddr, _vsize, raddr, rsize in self.sections:
            if name == '.text':
                return raddr, rsize
        raise SystemExit('没有 .text 段')

    def string_at(self, ea: int) -> str:
        off = self.rva_to_off(ea - self.image_base)
        if off is None:
            return '<不在任何段里>'
        end = self.data.index(b'\0', off)
        return self.data[off:end].decode('ascii', 'replace')

    def find_all(self, needle: bytes) -> list[int]:
        out, i = [], self.data.find(needle)
        while i >= 0:
            out.append(i)
            i = self.data.find(needle, i + 1)
        return out

    def pushes_of(self, ea: int) -> list[int]:
        """扫 `.text` 找 `push <ea>`（x86 的 `68 imm32`）。"""
        pat = struct.pack('<I', ea)
        start, size = self.text()
        hits = []
        for i in range(start, start + size - 4):
            if self.data[i - 1:i] == b'\x68' and self.data[i:i + 4] == pat:
                rva = self.off_to_rva(i - 1)
                if rva is not None:
                    hits.append(self.image_base + rva)
        return hits

    def prologue_before(self, ea: int, window: int = 4096) -> int | None:
        """从 `ea` 往回找最近的 `push ebp; mov ebp, esp`（`55 8B EC`）。"""
        off = self.rva_to_off(ea - self.image_base)
        if off is None:
            return None
        for back in range(window):
            p = off - back
            if p < 0:
                break
            if self.data[p:p + 3] == b'\x55\x8b\xec':
                rva = self.off_to_rva(p)
                if rva is not None:
                    return self.image_base + rva
        return None

    def disasm(self, ea: int, count: int = 40) -> list[str]:
        off = self.rva_to_off(ea - self.image_base)
        if off is None:
            return [f'{ea:#x}: 不在任何段里']
        md = Cs(CS_ARCH_X86, CS_MODE_32)
        lines = []
        for ins in md.disasm(self.data[off:off + count * 8], ea):
            lines.append(f'{ins.address:#010x}  {ins.mnemonic:8} {ins.op_str}')
            if len(lines) >= count:
                break
        return lines


def main() -> None:
    ap = argparse.ArgumentParser(description='直接反汇编 Core3D.dll（绕开 IDA 完整分析）')
    ap.add_argument('address', nargs='?', help='起始地址（十六进制，如 0x107368a0）')
    ap.add_argument('--dll', type=Path, default=DEFAULT_DLL)
    ap.add_argument('--count', type=int, default=40, help='打多少条指令')
    ap.add_argument('--find-str', help='找这个 ASCII 串，列出引用它的 push 与所属函数入口')
    ap.add_argument('--sym', help='找这个符号（修饰名或裸名）出现的所有位置')
    args = ap.parse_args()

    image = Image(args.dll)
    print(f'{args.dll.name}: machine={image.machine:#x} '
          f'({"PE32" if image.is_pe32 else "PE32+"}) image_base={image.image_base:#x}')
    for name, vaddr, vsize, _raddr, rsize in image.sections:
        print(f'  {name:10} vaddr={vaddr:#010x} vsize={vsize:#x} rsize={rsize:#x}')

    if args.sym:
        needle = args.sym.encode()
        hits = image.find_all(needle)
        print(f'\n符号 {args.sym!r} 命中 {len(hits)} 处：')
        for off in hits[:10]:
            rva = image.off_to_rva(off)
            where = f'rva {rva:#x}' if rva is not None else '（不在段里）'
            print(f'  off {off:#x} {where}')
        return

    if args.find_str:
        needle = args.find_str.encode()
        hits = image.find_all(needle)
        print(f'\n串 {args.find_str!r} 命中 {len(hits)} 处：')
        for off in hits[:10]:
            rva = image.off_to_rva(off)
            if rva is None:
                print(f'  off {off:#x}（不在段里）')
                continue
            ea = image.image_base + rva
            print(f'  off {off:#x} ea {ea:#x}')
            for push in image.pushes_of(ea):
                prologue = image.prologue_before(push)
                print(f'      push @ {push:#x}  函数入口 {prologue:#x}' if prologue
                      else f'      push @ {push:#x}  没找到函数入口')
        return

    if not args.address:
        ap.error('要么给地址，要么用 --find-str / --sym')

    ea = int(args.address, 16)
    print(f'\n--- 反汇编 {ea:#x}（{args.count} 条）---')
    for line in image.disasm(ea, args.count):
        print('  ' + line)


if __name__ == '__main__':
    main()
