"""Structural verification only: does not claim device execution."""
import gzip, hashlib, json, math, os, pathlib, re, struct, sys, zipfile, zlib

MAX_FONT_DIM = 2048
CDRAM_ALIGN = 256 * 1024
ICON_ATLAS_W = 512
ICON_ATLAS_H = 256
ICON_ATLAS_MAX_DIM = 64
UI_PAK_MAX_BYTES = 2_621_440      # 2.5 MiB
UI_QBC_MAX_BYTES = 524_288        # 512 KiB
UI_CDRAM_MAX_BYTES = 24 * 1024 * 1024  # 24 MiB

def next_pow2(n: int) -> int:
    return 1 if n <= 1 else 1 << (n - 1).bit_length()

def cdram_texture_bytes(w: int, h: int, texel_bytes: int) -> int:
    aligned_w = ((w + 7) // 8) * 8
    raw = aligned_w * h * texel_bytes
    return ((raw + CDRAM_ALIGN - 1) // CDRAM_ALIGN) * CDRAM_ALIGN

def estimate_font_cdram_bytes(glyph_count: int, cell_w: int, cell_h: int) -> int:
    """Mirror pocketjs/hosts/vita/src/font_paging.rs min-area page planner."""
    glyphs_per_page = (MAX_FONT_DIM // cell_w) * (MAX_FONT_DIM // cell_h)
    page_count = math.ceil(glyph_count / glyphs_per_page)
    total = 0
    for idx in range(page_count):
        first = idx * glyphs_per_page
        count = min(glyph_count - first, glyphs_per_page)
        max_cols = min(MAX_FONT_DIM // cell_w, count)
        best = None
        for cols in range(1, max_cols + 1):
            w = next_pow2(cols * cell_w)
            h = next_pow2(math.ceil(count / cols) * cell_h)
            if w > MAX_FONT_DIM or h > MAX_FONT_DIM:
                continue
            cand = (w * h, abs(w - h), w, h)
            if best is None or cand < best:
                best = cand
        assert best is not None, f'unpageable font {glyph_count}x({cell_w}x{cell_h})'
        total += cdram_texture_bytes(best[2], best[3], 1)
    return total

def estimate_icon_atlas_cdram_bytes(small_dims: list[tuple[int, int]]) -> int:
    """Mirror pocketjs/hosts/vita/src/graphics.rs shelf-packed 512x256 icon atlas."""
    if not small_dims:
        return 0
    pages = [[0, 0, 0]]  # [cursor_x, cursor_y, shelf_h]
    for w, h in small_dims:
        placed = False
        for p in pages:
            cx, cy, sh = p
            if cx + w <= ICON_ATLAS_W and cy + max(sh, h) <= ICON_ATLAS_H:
                p[0] = cx + w
                p[2] = max(sh, h)
                placed = True
                break
            ny = cy + sh
            if w <= ICON_ATLAS_W and ny + h <= ICON_ATLAS_H:
                p[0] = w
                p[1] = ny
                p[2] = h
                placed = True
                break
        if not placed:
            pages.append([w, 0, h])
    return len(pages) * cdram_texture_bytes(ICON_ATLAS_W, ICON_ATLAS_H, 4)

path=pathlib.Path(sys.argv[1]).resolve()
with zipfile.ZipFile(path) as z:
    names=z.namelist()
    assert len(names)==len(set(names)), 'duplicate ZIP entries'
    assert all(not n.startswith('/') and '..' not in pathlib.PurePosixPath(n).parts for n in names)
    assert z.testzip() is None, 'ZIP CRC failure'
    required={
        'eboot.bin','sce_sys/param.sfo','ui.js','ui.qbc','ui.pak',
        'cacert.pem','gddhy_list.json.gz','flymrp_list.json.gz','vmrp_data.txt.gz',
        'sce_sys/icon0.png','sce_sys/livearea/contents/bg.png',
        'sce_sys/livearea/contents/startup.png','sce_sys/livearea/contents/template.xml',
    }
    assert required.issubset(names),required-set(names)
    assert z.read('eboot.bin')[:4]==b'SCE\0','not a SELF'
    sfo=z.read('sce_sys/param.sfo')
    magic,version,keys,data,count=struct.unpack_from('<5I',sfo)
    assert magic==0x46535000
    fields={}
    for i in range(count):
        ko,fmt,length,capacity,do=struct.unpack_from('<HHIII',sfo,20+i*16)
        key=sfo[keys+ko:sfo.index(0,keys+ko)].decode()
        value=sfo[data+do:data+do+length]
        fields[key]=value.rstrip(b'\0').decode() if fmt==0x204 else int.from_bytes(value,'little')
    assert fields['TITLE_ID']=='MRPVITA01'
    assert fields['TITLE'] in ('Mrpemu', 'MRP Vita Development')
    assert re.fullmatch(r'\d{2}\.\d{2}', str(fields['APP_VER'])), f"invalid APP_VER format: {fields['APP_VER']}"
    repo_ver_file = pathlib.Path(__file__).resolve().parents[2] / 'VERSION'
    expected_ver = os.environ.get('MRP_APP_VER', '').strip().lstrip('vV')
    if not expected_ver and repo_ver_file.is_file():
        expected_ver = repo_ver_file.read_text(encoding='utf-8').strip().lstrip('vV')
    if expected_ver:
        assert fields['APP_VER'] == expected_ver, f"APP_VER {fields['APP_VER']} != expected {expected_ver}"
    # Enforce strict no-ROM / no-guest-font policy inside packaged VPK.
    forbidden = [n for n in names if n.lower().endswith(('.mrp', '.uc2'))]
    assert not forbidden, f'forbidden game/font resource bundled inside VPK: {forbidden}'
    assert fields['CATEGORY']=='gd'
    build_info=json.loads(z.read('build-info.json'))
    assert build_info['profile'] in ('release','dev')
    assert build_info['optimization']==(3 if build_info['profile']=='release' else 1)
    assert build_info['thumb_decoder'] in ('lookup','scan'), 'invalid Thumb decoder identity'
    assert build_info['arm_decoder'] in ('lookup','scan'), 'invalid ARM decoder identity'
    assert len(build_info['elf_sha256'])==64
    assert build_info['cached_ui_catalog'] is True
    assert build_info['ui_bytecode'] is True
    assert build_info['tls_ca_bundle'] is True
    assert build_info['execution_profile']=='opt-in-wall-time'
    assert build_info['vendored_arm32_cpu'] is True
    assert build_info['arm_jit']=='restricted-alu-v1'
    assert build_info['jit_default'] is False
    assert build_info['jit_switch']=='jit.enable'
    assert 'licenses/arm32_cpu-MIT.txt' in names, 'vendored interpreter licence missing'

    # Validate TLS CA bundle & bundled offline store catalogs.
    cacert = z.read('cacert.pem')
    assert len(cacert) >= 4096 and b'-----BEGIN CERTIFICATE-----' in cacert, 'invalid cacert.pem bundle'
    for gz_name in ('gddhy_list.json.gz', 'flymrp_list.json.gz', 'vmrp_data.txt.gz'):
        raw_gz = gzip.decompress(z.read(gz_name))
        assert len(raw_gz) > 0, f'empty decompressed store catalog: {gz_name}'
        if gz_name.endswith('.json.gz'):
            json.loads(raw_gz.decode('utf-8'))

    pak=z.read('ui.pak')
    assert len(pak) <= UI_PAK_MAX_BYTES, f'ui.pak exceeds 2.5 MiB budget: {len(pak)}'
    assert pak[:4]==b'DCPK' and struct.unpack_from('<H',pak,4)[0]==1
    count,directory,strings=struct.unpack_from('<III',pak,8)
    entries={}
    font_glyphs={}
    estimated_ui_cdram_bytes=0
    small_icon_dims=[]
    for i in range(count):
        off,length,nameoff=struct.unpack_from('<III',pak,directory+24*i+4)
        namelen=struct.unpack_from('<H',pak,directory+24*i+16)[0]
        assert off+length<=len(pak) and strings+nameoff+namelen<=len(pak)
        key=pak[strings+nameoff:strings+nameoff+namelen].decode()
        entries[key]=length
        if key.startswith('ui:font.'):
            font=pak[off:off+length]
            if font[:4]==b'DCFZ':
                assert len(font)>8, 'truncated DCFZ font blob'
                expected_len=struct.unpack_from('<I',font,4)[0]
                font=zlib.decompress(font[8:],-15)
                assert len(font)==expected_len, f'DCFZ length mismatch: {len(font)} != {expected_len}'
            assert font[:4]==b'DCFA' and struct.unpack_from('<H',font,4)[0]==3
            assert font[14]==2, 'Vita font must be density 2'
            density=font[14]
            glyphs=struct.unpack_from('<H',font,6)[0]
            cell_w,cell_h=font[8],font[9]
            assert len(font)==16+glyphs*8+glyphs*(cell_w*density)*(cell_h*density)
            font_glyphs[key]=glyphs
            estimated_ui_cdram_bytes+=estimate_font_cdram_bytes(glyphs,cell_w*density,cell_h*density)
            if key=='ui:font.19':
                assert glyphs<1000, f'ui:font.19 glyph bloat regression: {glyphs} >= 1000'
            if key=='ui:font.0':
                cmap={struct.unpack_from('<I',font,16+j*8)[0]:struct.unpack_from('<H',font,20+j*8)[0] for j in range(glyphs)}
                han={ord(bytes((a,b)).decode('gb2312')) for a in range(0xb0,0xf8) for b in range(0xa1,0xff) if not (a==0xd7 and b>=0xfa)}
                assert len(han)==6763
                assert all(cmap.get(cp,0)>0 for cp in han),'missing common Chinese title glyphs'
        elif key.startswith('ui:img.'):
            blob=pak[off:off+length]
            assert len(blob)>=8, f'truncated image blob: {key}'
            w,h=struct.unpack_from('<HH',blob,0)
            if w<=ICON_ATLAS_MAX_DIM and h<=ICON_ATLAS_MAX_DIM:
                small_icon_dims.append((w,h))
            else:
                estimated_ui_cdram_bytes+=cdram_texture_bytes(w,h,4)
    estimated_ui_cdram_bytes+=estimate_icon_atlas_cdram_bytes(small_icon_dims)
    assert estimated_ui_cdram_bytes <= UI_CDRAM_MAX_BYTES, (
        f'estimated UI CDRAM exceeds 24 MiB budget: {estimated_ui_cdram_bytes} bytes'
    )
    # Chinese UI uses slot0/slot19; header/bold slots and icons use ui:font.* and ui:img.*.
    assert {'ui:font.0', 'ui:font.19', 'ui:styles'}.issubset(entries), set(entries)
    assert all(
        k in {'ui:font.0', 'ui:font.2', 'ui:font.7', 'ui:font.19', 'ui:font.20', 'ui:styles'}
        or k.startswith('ui:img.')
        for k in entries
    ), set(entries)
    qbc=z.read('ui.qbc')
    # BC_VERSION 5 header byte: the device reader rejects any other version.
    assert qbc[0]==5, 'ui.qbc is not a QuickJS BC_VERSION 5 image'
    assert 1024 < len(qbc) <= UI_QBC_MAX_BYTES, f'ui.qbc out of size bounds (1 KiB..512 KiB): {len(qbc)}'
    js_bytes=z.read('ui.js')
    assert build_info['ui_js_sha256']==hashlib.sha256(js_bytes).hexdigest(), 'stale or mismatched ui_js_sha256'
    assert build_info['ui_qbc_sha256']==hashlib.sha256(qbc).hexdigest(), 'stale or mismatched ui_qbc_sha256'
    js=js_bytes.decode()
    assert 'frame' in js and ('Mrpemu' in js or 'Mrpemu-vita' in js) and ('游戏已暂停' in js or '暂停 / 菜单' in js) and 'mrp' in js
    result={
        'file':path.name,
        'sha256':hashlib.sha256(path.read_bytes()).hexdigest(),
        'bytes':path.stat().st_size,
        'sfo':fields,
        'build_info':build_info,
        'pak_entries':entries,
        'font_glyphs':font_glyphs,
        'estimated_ui_cdram_bytes':estimated_ui_cdram_bytes,
        'files':{i.filename:i.file_size for i in z.infolist()},
        'device_tested':False,
    }
print(json.dumps(result,indent=2))
path.with_suffix('.verification.json').write_text(json.dumps(result,indent=2)+'\n')
