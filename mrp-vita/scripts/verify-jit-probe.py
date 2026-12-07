"""Structural verification only; device execution is NOT claimed."""
import hashlib,json,pathlib,struct,sys,zipfile
p=pathlib.Path(sys.argv[1]).resolve()
with zipfile.ZipFile(p) as z:
    names=z.namelist()
    assert len(names)==len(set(names)) and z.testzip() is None
    assert all(not n.startswith('/') and '..' not in pathlib.PurePosixPath(n).parts for n in names)
    assert {'eboot.bin','sce_sys/param.sfo','build-info.json','sce_sys/icon0.png','sce_sys/livearea/contents/template.xml'}.issubset(names)
    sfo=z.read('sce_sys/param.sfo')
    magic,version,keys,data,count=struct.unpack_from('<5I',sfo)
    assert magic==0x46535000
    fields={}
    for i in range(count):
        ko,fmt,length,capacity,do=struct.unpack_from('<HHIII',sfo,20+i*16)
        key=sfo[keys+ko:sfo.index(0,keys+ko)].decode()
        raw=sfo[data+do:data+do+length]
        fields[key]=raw.rstrip(b'\0').decode() if fmt==0x204 else int.from_bytes(raw,'little')
    assert fields['TITLE_ID']=='MRPJIT001' and fields['APP_VER']=='00.01'
    assert fields['TITLE']=='MRP JIT Probe 01'
    info=json.loads(z.read('build-info.json'))
    assert info['game_jit'] is False and info['device_tested'] is False
    eboot=z.read('eboot.bin')
    assert eboot[:4]==b'SCE\0'
    # SceSelfHeader appinfo_offset at0x38; SceSelfAppInfo begins with authid u64.
    appinfo=struct.unpack_from('<Q',eboot,0x38)[0]
    assert appinfo+8<=len(eboot)
    authid=struct.unpack_from('<Q',eboot,appinfo)[0]
    assert authid==0x2f00000000000002,hex(authid)
    result={'file':p.name,'sha256':hashlib.sha256(p.read_bytes()).hexdigest(),'bytes':p.stat().st_size,'sfo':fields,'actual_self_authid':hex(authid),'build_info':info,'device_tested':False}
print(json.dumps(result,indent=2))
out=p.with_suffix('.verification.json')
if out.exists(): raise RuntimeError('refusing overwrite of verification record')
out.write_text(json.dumps(result,indent=2)+'\n')
