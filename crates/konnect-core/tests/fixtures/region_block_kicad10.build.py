"""Compose region_block_kicad10.kicad_sch and its child (see the README).

usage: region_block_kicad10.build.py STOCK_SYMBOL_DIR OUTPUT_DIR
"""
import base64
import struct
import sys
import zlib

S = sys.argv[1].rstrip("/") + "/"
OUT = sys.argv[2]
def lib(name,sym):
    t=open(S+name+'.kicad_sym').read(); i=t.index('\t(symbol "%s"\n'%sym); d=0;j=i;q=False
    while True:
        c=t[j]
        if c=='"' and t[j-1]!='\\': q=not q
        if not q: d+= (c=='(')-(c==')')
        j+=1
        if d==0 and c==')': break
    return t[i:j].replace('(symbol "%s"'%sym,'(symbol "%s:%s"'%(name,sym),1)
n=[0]
ROOT='37000000-0000-4000-8000-0000000000ff'
def u():
    n[0]+=1; return '(uuid "37000000-0000-4000-8000-%012x")'%n[0]
def lastu(): return '37000000-0000-4000-8000-%012x'%n[0]
EF='(effects (font (size 1.27 1.27)))'
def sym(l,ref,val,x,y,extra='',fx=None):
    fx=fx if fx is not None else x+2.54
    return f'(symbol (lib_id "{l}") (at {x} {y} 0) (unit 1) (body_style 1) (exclude_from_sim no) (in_bom yes) (on_board yes) (dnp no) {extra} {u()} (property "Reference" "{ref}" (at {fx} {y-1.27} 0) {EF}) (property "Value" "{val}" (at {x+2.54} {y+1.27} 0) {EF}) (property "Footprint" "" (at {x} {y} 0) (hide yes) {EF}) (instances (project "region_block_kicad10" (path "/{ROOT}" (reference "{ref}") (unit 1)))))'
def wire(x1,y1,x2,y2,t='wire'): return f'({t} (pts (xy {x1} {y1}) (xy {x2} {y2})) (stroke (width 0) (type default)) {u()})'
def junc(x,y): return f'(junction (at {x} {y}) (diameter 0) (color 0 0 0 0) {u()})'
def label(t,x,y,k='label',extra=''): return f'({k} "{t}" {extra} (at {x} {y} 0) (effects (font (size 1.27 1.27)) (justify left bottom)) {u()})'
ST='(stroke (width 0) (type default))'; FI='(fill (type none))'
def poly(*p): return '(polyline (pts '+' '.join(f'(xy {x} {y})' for x,y in p)+f') {ST} {FI} {u()})'
def area(x1,y1,x2,y2,fl='(dnp yes)'): return f'(rule_area (exclude_from_sim no) (in_bom yes) (on_board yes) {fl} {poly((x1,y1),(x2,y1),(x2,y2),(x1,y2),(x1,y1))})'
def sheet(items,root=ROOT,pre=''):
    L='\n'.join([lib('Device','R'),lib('power','VCC'),lib('power','GND')])
    return f'(kicad_sch (version 20250114) (generator "eeschema") (generator_version "9.0") (uuid "{root}") (paper "A4") (title_block (title "Region block")) (lib_symbols {L}) {pre}\n'+'\n'.join(items)+f'\n(sheet_instances (path "/" (page "1"))) (embedded_fonts no))'
CHILD='37000000-0000-4000-8000-00000000c000'
lb=lambda s,extra: s.replace('(instances',extra+' (instances',1)
nc=lambda x,y: f'(no_connect (at {x} {y}) {u()})'
ent=lambda x,y: f'(bus_entry (at {x} {y}) (size 2.54 2.54) (stroke (width 0) (type default)) {u()})'
ids={}
def m(name,s): ids[name]=lastu(); return s
it=[]
add=lambda s: (it.append(s))
# ── block ──
add(m('R1',sym('Device:R','R1','1k',101.6,76.2)))
add(sym('power:VCC','#PWR01','VCC',101.6,68.58)); add(wire(101.6,68.58,101.6,72.39))
add(wire(101.6,80.01,101.6,85.09)); add(wire(101.6,85.09,114.3,85.09)); add(wire(101.6,85.09,101.6,88.9))
add(junc(101.6,85.09)); add(junc(114.3,85.09)); add(wire(114.3,85.09,120.65,85.09))
NCP=f'(property "Netclass" "FAST" (at 107.95 87.63 0) (hide yes) {EF})'
l=label('SIG',107.95,85.09); add(l[:-1]+' '+NCP+')')
add(sym('Device:R','R2','2k',101.6,92.71)); add(sym('power:GND','#PWR02','GND',101.6,96.52))
add(sym('Device:R','R3','3k',114.3,81.28)); add(nc(114.3,77.47))
g=label('OUT',120.65,85.09,'global_label','(shape output)'); add(g[:-1]+f' (property "Intersheetrefs" "${{INTERSHEET_REFS}}" (at 128.27 85.09 0) (hide yes) {EF}))')
add(f'(netclass_flag "" (length 2.54) (shape round) (at 110.49 85.09 0) {EF} {u()} (property "Netclass" "SLOW" (at 111.76 82.55 0) (effects (font (size 1.27 1.27) (italic yes)) (justify left))))')
add(sym('Device:R','R4','4k',114.3,97.79)); add(label('HB',114.3,93.98,'hierarchical_label','(shape input)')); add(sym('power:GND','#PWR03','GND',114.3,101.6))
add(area(107.95,91.44,121.92,106.68))
add(wire(127,66.04,127,86.36,'bus')); add(label('D[0..1]',127,66.04))
add(ent(127,71.12)); add(wire(129.54,73.66,137.16,73.66)); add(label('D0',132.08,73.66))
add(ent(127,73.66)); add(wire(129.54,76.2,137.16,76.2)); add(label('D1',132.08,76.2))
pin=lambda n,y: f'(pin "{n}" bidirectional (at 137.16 {y} 180) {u()} (effects (font (size 1.27 1.27)) (justify left)))'
add(f'(sheet (at 137.16 71.12) (size 12.7 10.16) (exclude_from_sim no) (in_bom yes) (on_board yes) (dnp no) {ST} (fill (color 0 0 0 0)) (uuid "{CHILD}") (property "Sheetname" "Child" (at 137.16 70.4084 0) (effects (font (size 1.27 1.27)) (justify left bottom))) (property "Sheetfile" "region_block_child_kicad10.kicad_sch" (at 137.16 81.8646 0) (effects (font (size 1.27 1.27)) (justify left top))) {pin("D0",73.66)} {pin("D1",76.2)} (instances (project "region_block_kicad10" (path "/{ROOT}" (page "2")))))')
add(f'(text "block note (at 1 2)" (exclude_from_sim no) (at 95.25 63.5 0) {EF} {u()})')
add(f'(text_box "boxed" (exclude_from_sim no) (at 129.54 91.44 0) (size 15.24 7.62) (margins 0.9525 0.9525 0.9525 0.9525) {ST} {FI} {EF} {u()})')
add(f'(rectangle (start 92.71 64.77) (end 97.79 69.85) {ST} {FI} {u()})')
add(f'(circle (center 95.25 74.93) (radius 1.27) {ST} {FI} {u()})')
add(f'(arc (start 92.71 80.01) (mid 93.98 78.74) (end 95.25 80.01) {ST} {FI} {u()})')
add(f'(bezier (pts (xy 92.71 86.36) (xy 93.98 83.82) (xy 95.25 88.9) (xy 96.52 86.36)) {ST} {FI} {u()})')
add(poly((92.71,90.17),(96.52,90.17)))
add(f'(table (column_count 1) (border (external yes) (header no) (stroke (width 0) (type default))) (separators (rows yes) (cols yes) (stroke (width 0) (type default))) (column_widths 10.16) (row_heights 5.08) {u()} (cells (table_cell "cell" (exclude_from_sim no) (at 129.54 101.6 0) (size 10.16 5.08) (margins 0.9525 0.9525 0.9525 0.9525) (span 1 1) {FI} {EF} {u()})))')
import zlib,struct,base64
def png():
    c=lambda t,d: struct.pack('>I',len(d))+t+d+struct.pack('>I',zlib.crc32(t+d))
    return base64.b64encode(b'\x89PNG\r\n\x1a\n'+c(b'IHDR',struct.pack('>IIBBBBB',1,1,8,2,0,0,0))+c(b'IDAT',zlib.compress(b'\0\xff\0\0'))+c(b'IEND',b'')).decode()
add(f'(image (at 143.51 104.14) (scale 1) {u()} (data "{png()}"))')
# ── outside ──
add(m('R9',sym('Device:R','R9','9k',177.8,76.2))); add(sym('power:VCC','#PWR04','VCC',177.8,72.39))
add(wire(177.8,80.01,182.88,80.01)); add(label('SIG',182.88,80.01))
add(sym('Device:R','R10','10k',190.5,76.2)); add(sym('power:GND','#PWR05','GND',190.5,72.39).replace('72.39 0','72.39 180',1))
add(wire(190.5,80.01,203.2,80.01)); add(label('OTHER',203.2,80.01))
add(wire(215.9,66.04,215.9,86.36,'bus')); add(label('E[0..1]',215.9,66.04))
add(f'(rectangle (start 85.09 55.88) (end 228.6 170.18) {ST} {FI} {u()})')
add(f'(group "mixed" {u()} (members "{ids["R1"]}" "{ids["R9"]}"))')
p=OUT+'/region_block_kicad10.kicad_sch'
open(p,'w').write(sheet(it,pre='(bus_alias "ALIAS" (members "D0" "D1"))'))
c=[sym('Device:R','R20','20k',76.2,76.2),label('D0',76.2,72.39,'hierarchical_label','(shape bidirectional)'),label('D1',76.2,80.01,'hierarchical_label','(shape bidirectional)')]
c=[s.replace(f'(path "/{ROOT}"',f'(path "/{ROOT}/{CHILD}"') for s in c]
q=OUT+'/region_block_child_kicad10.kicad_sch'
open(q,'w').write(sheet(c,root='37000000-0000-4000-8000-00000000c0ff'))
