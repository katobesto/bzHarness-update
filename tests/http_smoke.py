"""Integration tests against a local bzsite process, using disposable data only."""
import hashlib
import http.client
import json
import os
import pathlib
import re
import socket
import struct
import subprocess
import sys
import tempfile
import time
import unittest
import urllib.parse
import uuid

BIN = pathlib.Path(sys.argv.pop(1) if len(sys.argv)>1 else 'target/debug/bzsite').resolve()
TOKEN = 'unit-test-only-' + 'a' * 40
PASSWORD = 'local-test-password-123'
SHA = lambda b: hashlib.sha256(b).hexdigest()

def fixture_pe(extra=b''):
    data=bytearray(512)
    data[:2]=b'MZ'
    struct.pack_into('<I',data,60,64)
    data[64:68]=b'PE\x00\x00'
    struct.pack_into('<H',data,68,0x8664)
    struct.pack_into('<H',data,86,0x0002)
    struct.pack_into('<H',data,88,0x020b)
    return bytes(data)+extra

def multipart(fields, asset=None, filename='bz.exe'):
    boundary=uuid.uuid4().hex
    lines=[]
    for k,v in fields.items():
        lines.append(f'--{boundary}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode())
    if asset is not None:
        lines.extend([f'--{boundary}\r\nContent-Disposition: form-data; name="asset"; filename="{filename}"\r\nContent-Type: application/octet-stream\r\n\r\n'.encode(),asset,b'\r\n'])
    lines.append(f'--{boundary}--\r\n'.encode())
    return b''.join(lines),f'multipart/form-data; boundary={boundary}'

class Smoke(unittest.TestCase):
    def setUp(self):
        self.temp=tempfile.TemporaryDirectory()
        self.root=pathlib.Path(self.temp.name)
        self.volume=self.root/'releases'; self.volume.mkdir()
        self.legacy='rust-v0.1.0-123abcd'
        ld=self.volume/self.legacy; ld.mkdir()
        old=fixture_pe(b'legacy')
        (ld/'old.exe').write_bytes(old)
        (ld/'release.json').write_text(json.dumps(dict(tag=self.legacy,name='Old release',published_at='2026-01-01T00:00:00Z',commit='123abcd',asset='old.exe',size=len(old),sha256=SHA(old),notes='legacy')))
        self.old=old
        self.secret=subprocess.check_output([str(BIN),'--hash-password'],input=PASSWORD.encode()).decode().strip()
        self.proc=None
        self.start()
    def start(self,enabled=True):
        with socket.socket() as sock:
            sock.bind(('127.0.0.1',0))
            self.port=sock.getsockname()[1]
        self.base=f'http://127.0.0.1:{self.port}'
        env={**os.environ,'PORT':str(self.port),'BZH_RELEASES_DIR':str(self.volume),'BZH_WEB_DIR':str(pathlib.Path.cwd()),'BZH_PUBLIC_BASE':self.base,'BZH_SYNC_SECONDS':'0','BZH_MAX_UPLOAD_BYTES':'1024'}
        for key in ('BZH_ADMIN_PASSWORD_HASH','BZH_PUBLISH_TOKEN'): env.pop(key,None)
        if enabled: env.update(BZH_ADMIN_PASSWORD_HASH=self.secret,BZH_PUBLISH_TOKEN=TOKEN)
        self.proc=subprocess.Popen([str(BIN)],env=env,stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        for _ in range(100):
            try:
                if self.req('GET','/health')[0]==200:return
            except OSError:time.sleep(.03)
        self.fail('server failed to start')
    def stop(self):
        if self.proc:
            self.proc.terminate(); self.proc.wait(timeout=10);self.proc=None
    def tearDown(self):
        self.stop();self.temp.cleanup()
    def req(self,method,path,body=None,headers=None):
        c=http.client.HTTPConnection('127.0.0.1',self.port,timeout=10)
        try:
            c.request(method,path,body=body,headers=headers or {})
            r=c.getresponse()
            return r.status,dict(r.getheaders()),r.read()
        finally:c.close()
    def latest(self):
        status,_,body=self.req('GET','/update/latest.json')
        self.assertEqual(status,200)
        return json.loads(body)
    def publish(self,version='0.2.0',commit='abcdef1',asset=None,token=TOKEN,**extra):
        asset=fixture_pe(b'new') if asset is None else asset
        fields=dict(version=version,commit=commit,name='Test release',notes='Notes <script>unsafe</script>',sha256=SHA(asset))
        fields.update(extra)
        body,ct=multipart(fields,asset)
        return self.req('POST','/api/admin/releases',body,{'Content-Type':ct,'Authorization':'Bearer '+token})
    def test_existing_routes_and_assets(self):
        m=self.latest();self.assertEqual(m['tag'],self.legacy)
        self.assertEqual(m['asset']['sha256'],SHA(self.old))
        self.assertEqual(set(m),{'tag','name','notes','publishedAt','asset','repo','source'})
        self.assertEqual(self.req('GET','/update/download/'+self.legacy)[2],self.old)
        page=self.req('GET','/')[2]
        self.assertIn(b'Ligero.',page)
        self.assertIn(b'/update/download/'+self.legacy.encode(),page)
        self.assertIn(b'/update/'+self.legacy.encode(),page)
        self.assertNotIn(b'<!--PRIMARY_ACTION-->',page)
        self.assertIn(b'Ligero, local',page)
        self.assertIn(self.legacy.encode(),self.req('GET','/')[2])
        self.assertIn(b'legacy',self.req('GET','/update/'+self.legacy)[2])
        self.assertEqual(self.req('GET','/assets/hero.png')[0],200)
        actual=self.req('GET','/assets/browser-live.png')
        self.assertEqual(actual[0],200)
        self.assertTrue(actual[2].startswith(b'\x89PNG'))
        self.assertIn(b'/assets/browser-live.png',page)
        # El historial público ya no existe: solo la última versión.
        self.assertNotIn(b'Historial de versiones',page)
        self.assertEqual(self.req('GET','/update/download/%2e%2e')[0],404)
    def test_mini_page(self):
        status,headers,page=self.req('GET','/mini')
        self.assertEqual(status,200)
        self.assertIn('text/html',headers['content-type'])
        self.assertNotIn(b'/* SITE_CSS */',page)
        self.assertNotIn(b'/update/download/',page)
        sums=dict(reversed(line.split()) for line in pathlib.Path('mini/SHA256SUMS').read_text().splitlines())
        # Mini se siembra desde la imagen al volumen: tres descargas (Windows,
        # Linux y macOS Apple Silicon). Ya no se ofrece el dmg de Intel.
        for platform in ('windows','linux','macos'):
            self.assertIn(f'/mini/download/{platform}'.encode(),page)
        served={}
        for platform in ('windows','linux','macos','macos-arm64'):
            status,headers,data=self.req('GET','/mini/download/'+platform)
            self.assertEqual(status,200)
            name=headers['content-disposition'].split('"')[1]
            self.assertEqual(SHA(data),sums[name])
            self.assertIn(sums[name].encode(),page)
            served[platform]=name
        # «macos» es el alias de Apple Silicon: sirve el mismo dmg que «macos-arm64».
        self.assertEqual(served['macos'],'bzharness-mini-0.1.0-macos-arm64.dmg')
        self.assertEqual(served['macos'],served['macos-arm64'])
        # Intel ya no se ofrece.
        self.assertEqual(self.req('GET','/mini/download/macos-x64')[0],404)
        # Nombres que no son una plataforma: ni el nombre del fichero ni sinónimos.
        for bad in ('mac','darwin','osx','bzharness-mini-0.1.0-macos-arm64.dmg'):
            self.assertEqual(self.req('GET','/mini/download/'+bad)[0],404)
        self.assertEqual(self.latest()['tag'],self.legacy)
        self.assertIn(b'/assets/mini-tui.png',page)
        self.assertEqual(self.req('GET','/assets/mini-tui.png')[0],200)
        self.assertIn('¿Prefieres consola? <a href="/mini">'.encode(),self.req('GET','/')[2])
    def test_mini_panel_upload(self):
        form=urllib.parse.urlencode({'password':PASSWORD})
        status,headers,_=self.req('POST','/admin/login',form,{'Content-Type':'application/x-www-form-urlencoded','Origin':self.base})
        cookie=headers['set-cookie'].split(';')[0]
        _,_,panel=self.req('GET','/admin',headers={'Cookie':cookie})
        csrf=re.search(r'const csrf = "([a-f0-9]+)"',panel.decode()).group(1)
        H={'Cookie':cookie,'X-CSRF-Token':csrf,'Origin':self.base}
        # El panel muestra el grupo Mini y los dos grupos diferenciados.
        self.assertIn(b'bzHarness Mini',panel)
        self.assertIn(b'app de escritorio',panel)
        def mp(fields,files):
            b=uuid.uuid4().hex;parts=[]
            for k,v in fields.items(): parts.append(f'--{b}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode())
            for k,(n,d) in files.items(): parts.extend([f'--{b}\r\nContent-Disposition: form-data; name="{k}"; filename="{n}"\r\n\r\n'.encode(),d,b'\r\n'])
            parts.append(f'--{b}--\r\n'.encode());return b''.join(parts),f'multipart/form-data; boundary={b}'
        zip1=b'PK\x03\x04'+b'\0'*100
        tgz=b'\x1f\x8b'+b'\0'*100
        dmg1=b'D'*100+b'koly'+b'\0'*508
        # Sin sesión: 401
        body,ct=mp({},{'asset_windows':('m.zip',zip1)})
        self.assertEqual(self.req('POST','/admin/mini',body,{'Content-Type':ct})[0],401)
        # Sube los tres ficheros con versión
        body,ct=mp({'version':'9.9.9'},{'asset_windows':('m.zip',zip1),'asset_linux':('m.tar.gz',tgz),'asset_macos':('m.dmg',dmg1)})
        st,_,out=self.req('POST','/admin/mini',body,{**H,'Content-Type':ct});self.assertEqual(st,200,out)
        page=self.req('GET','/mini')[2]
        self.assertIn(b'9.9.9',page)
        self.assertEqual(self.req('GET','/mini/download/windows')[2],zip1)
        self.assertEqual(self.req('GET','/mini/download/linux')[2],tgz)
        self.assertEqual(self.req('GET','/mini/download/macos')[2],dmg1)
        # Los ficheros sembrados quedan sustituidos en la página.
        self.assertNotIn(b'bzharness-mini-0.1.0-macos-arm64.dmg',page)
        # zip inválido: 400
        body,ct=mp({},{'asset_windows':('m.zip',b'notazip')})
        self.assertEqual(self.req('POST','/admin/mini',body,{**H,'Content-Type':ct})[0],400)
        # dmg de macOS sustituye sólo ese slot; los demás se conservan.
        dmg2=b'X'*100+b'koly'+b'\0'*508
        body,ct=mp({},{'asset_macos':('m2.dmg',dmg2)})
        st,_,out=self.req('POST','/admin/mini',body,{**H,'Content-Type':ct});self.assertEqual(st,200,out)
        self.assertEqual(self.req('GET','/mini/download/macos')[2],dmg2)
        self.assertEqual(self.req('GET','/mini/download/windows')[2],zip1)
    def test_publish_api_and_restart(self):
        self.assertEqual(self.publish(prerelease='true')[0],201)
        self.assertEqual(self.latest()['tag'],self.legacy)
        page=self.req('GET','/')[2]
        # La portada solo anuncia la última estable: las preliminares no se muestran.
        self.assertNotIn(b'PRELIMINAR',page)
        self.assertIn(b'/update/download/'+self.legacy.encode(),page)
        status,_,body=self.publish(version='0.3.0',commit='abcdef2')
        self.assertEqual(status,201)
        m=json.loads(body); self.assertEqual(m['tag'],'v0.3.0-abcdef2')
        self.assertEqual(self.latest()['tag'],m['tag'])
        self.assertEqual(self.req('GET','/update/download/'+m['tag'])[2],fixture_pe(b'new'))
        self.assertIn(b'&lt;script&gt;',self.req('GET','/update/'+m['tag'])[2])
        self.assertEqual(self.publish(version='0.3.0',commit='abcdef2')[0],200)
        self.assertEqual(self.publish(version='0.3.0',commit='abcdef2',asset=fixture_pe(b'different'))[0],409)
        self.assertEqual(self.publish(version='0.1.0',commit='abcdef3')[0],409)
        self.assertEqual(self.latest()['tag'],m['tag'])
        self.stop();self.start()
        self.assertEqual(self.latest()['tag'],m['tag'])
        self.assertEqual(self.req('GET','/update/download/'+self.legacy)[2],self.old)
    def test_macos_attach_and_download(self):
        def mp(fields,files):
            b=uuid.uuid4().hex;parts=[]
            for k,v in fields.items(): parts.append(f'--{b}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode())
            for k,(n,d) in files.items(): parts.extend([f'--{b}\r\nContent-Disposition: form-data; name="{k}"; filename="{n}"\r\n\r\n'.encode(),d,b'\r\n'])
            parts.append(f'--{b}--\r\n'.encode());return b''.join(parts),f'multipart/form-data; boundary={b}'
        H=lambda ct:{'Content-Type':ct,'Authorization':'Bearer '+TOKEN}
        dmg=b'D'*100+b'koly'+b'\0'*508
        tgz=b'\x1f\x8b'+b'T'*100
        f=dict(version='0.4.0',commit='abcdef9')
        # adjuntar sin release previa: 404
        body,ct=mp(f,{'asset_mac_dmg':('bz.dmg',dmg)});self.assertEqual(self.req('POST','/api/admin/releases',body,H(ct))[0],404)
        self.assertEqual(self.publish(version='0.4.0',commit='abcdef9')[0],201)
        m=self.latest();self.assertNotIn('mac',m)
        # archivo que no es dmg
        body,ct=mp(f,{'asset_mac_dmg':('bz.dmg',b'x'*700)});self.assertEqual(self.req('POST','/api/admin/releases',body,H(ct))[0],400)
        body,ct=mp({**f,'mac_arch':'arm64'},{'asset_mac_dmg':('bz.dmg',dmg),'asset_mac_app':('bz.app.tar.gz',tgz)})
        st,_,out=self.req('POST','/api/admin/releases',body,H(ct));self.assertEqual(st,200,out)
        m=self.latest();self.assertEqual(m['mac']['arch'],'arm64')
        self.assertEqual(m['mac']['dmg']['sha256'],SHA(dmg))
        self.assertEqual(self.req('GET','/update/download/'+m['tag']+'/mac-dmg')[2],dmg)
        self.assertEqual(self.req('GET','/update/download/'+m['tag']+'/mac-app')[2],tgz)
        self.assertEqual(self.req('GET','/update/download/'+m['tag']+'/otro')[0],404)
        self.assertEqual(self.req('GET','/update/download/'+m['tag'])[2],fixture_pe(b'new'))
        self.assertIn(b'mac-dmg',self.req('GET','/')[2])
        self.stop();self.start();self.assertIn('mac',self.latest())
    def test_linux_attach_and_download(self):
        def mp(fields,files):
            b=uuid.uuid4().hex;parts=[]
            for k,v in fields.items(): parts.append(f'--{b}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode())
            for k,(n,d) in files.items(): parts.extend([f'--{b}\r\nContent-Disposition: form-data; name="{k}"; filename="{n}"\r\n\r\n'.encode(),d,b'\r\n'])
            parts.append(f'--{b}--\r\n'.encode());return b''.join(parts),f'multipart/form-data; boundary={b}'
        H=lambda ct:{'Content-Type':ct,'Authorization':'Bearer '+TOKEN}
        elf=b'\x7fELF'+b'\0'*100          # .AppImage / binario portable
        deb=b'!<arch>\n'+b'\0'*100        # .deb
        f=dict(version='0.5.0',commit='abcdef8')
        # adjuntar linux sin release previa: 404
        body,ct=mp(f,{'asset_linux':('bz.AppImage',elf)});self.assertEqual(self.req('POST','/api/admin/releases',body,H(ct))[0],404)
        self.assertEqual(self.publish(version='0.5.0',commit='abcdef8')[0],201)
        m=self.latest();self.assertNotIn('linux',m)
        # archivo que no es de Linux: 400
        body,ct=mp(f,{'asset_linux':('bz.AppImage',b'x'*700)});self.assertEqual(self.req('POST','/api/admin/releases',body,H(ct))[0],400)
        # adjuntar un AppImage (ELF)
        body,ct=mp(f,{'asset_linux':('bz.AppImage',elf)})
        st,_,out=self.req('POST','/api/admin/releases',body,H(ct));self.assertEqual(st,200,out)
        m=self.latest();self.assertEqual(m['linux']['sha256'],SHA(elf))
        self.assertEqual(self.req('GET','/update/download/'+m['tag']+'/linux')[2],elf)
        self.assertEqual(self.req('GET','/update/download/'+m['tag'])[2],fixture_pe(b'new'))
        # el botón de Linux aparece en la portada
        self.assertIn(b'/update/download/'+m['tag'].encode()+b'/linux',self.req('GET','/')[2])
        # adjuntar un .deb sustituye el linux anterior
        body,ct=mp(f,{'asset_linux':('bz.deb',deb)})
        st,_,out=self.req('POST','/api/admin/releases',body,H(ct));self.assertEqual(st,200,out)
        m=self.latest();self.assertEqual(m['linux']['name'],'bz.deb')
        self.assertEqual(self.req('GET','/update/download/'+m['tag']+'/linux')[2],deb)
        # persiste tras reinicio
        self.stop();self.start();self.assertIn('linux',self.latest())
    def test_replace_files_panel(self):
        def mp(fields,files):
            b=uuid.uuid4().hex;parts=[]
            for k,v in fields.items(): parts.append(f'--{b}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode())
            for k,(n,d) in files.items(): parts.extend([f'--{b}\r\nContent-Disposition: form-data; name="{k}"; filename="{n}"\r\n\r\n'.encode(),d,b'\r\n'])
            parts.append(f'--{b}--\r\n'.encode());return b''.join(parts),f'multipart/form-data; boundary={b}'
        # sesión de panel + CSRF
        form=urllib.parse.urlencode({'password':PASSWORD})
        status,headers,_=self.req('POST','/admin/login',form,{'Content-Type':'application/x-www-form-urlencoded','Origin':self.base})
        cookie=headers['set-cookie'].split(';')[0]
        _,_,panel=self.req('GET','/admin',headers={'Cookie':cookie})
        csrf=re.search(r'const csrf = "([a-f0-9]+)"',panel.decode()).group(1)
        H={'Cookie':cookie,'X-CSRF-Token':csrf,'Origin':self.base}
        self.assertEqual(self.publish(version='0.6.0',commit='abcdef7')[0],201)
        tag='v0.6.0-abcdef7'
        dmg1=b'D'*100+b'koly'+b'\0'*508
        dmg2=b'X'*100+b'koly'+b'\0'*508
        # sin sesión: 401
        body,ct=mp({'mac_arch':'arm64'},{'asset_mac_dmg':('one.dmg',dmg1)})
        self.assertEqual(self.req('POST',f'/admin/releases/{tag}/files',body,{'Content-Type':ct})[0],401)
        # añadir un dmg a una release que aún no tiene macOS
        body,ct=mp({'mac_arch':'arm64'},{'asset_mac_dmg':('one.dmg',dmg1)})
        st,_,out=self.req('POST',f'/admin/releases/{tag}/files',body,{**H,'Content-Type':ct});self.assertEqual(st,200,out)
        m=json.loads(out);self.assertEqual(m['mac']['dmg']['sha256'],SHA(dmg1));self.assertEqual(m['mac']['arch'],'arm64')
        # reemplazar por un dmg con otro hash (el modo adjuntar daría 409; este sí)
        body,ct=mp({},{'asset_mac_dmg':('two.dmg',dmg2)})
        st,_,out=self.req('POST',f'/admin/releases/{tag}/files',body,{**H,'Content-Type':ct});self.assertEqual(st,200,out)
        m=json.loads(out);self.assertEqual(m['mac']['dmg']['sha256'],SHA(dmg2));self.assertEqual(m['mac']['dmg']['name'],'two.dmg')
        self.assertEqual(self.req('GET',f'/update/download/{tag}/mac-dmg')[2],dmg2)
        # el fichero antiguo se borra del disco
        names=os.listdir(self.volume/tag)
        self.assertIn('two.dmg',names);self.assertNotIn('one.dmg',names)
        # sin archivo: 400
        body,ct=mp({}, {})
        self.assertEqual(self.req('POST',f'/admin/releases/{tag}/files',body,{**H,'Content-Type':ct})[0],400)
    def test_bad_uploads_not_visible(self):
        self.assertEqual(self.publish(token='wrong')[0],401)
        self.assertEqual(self.publish(sha256='0'*64)[0],400)
        self.assertEqual(self.publish(version='../x')[0],400)
        self.assertEqual(self.publish(commit='nothex!')[0],400)
        self.assertEqual(self.publish(asset=b'not-an-executable')[0],400)
        self.assertEqual(self.publish(asset=fixture_pe(b'x'*1024))[0],413)
        body,ct=multipart({'version':'0.2.0'},fixture_pe(), '../x.exe')
        self.assertEqual(self.req('POST','/api/admin/releases',body,{'Content-Type':ct,'Authorization':'Bearer '+TOKEN})[0],400)
        self.assertEqual(self.latest()['tag'],self.legacy)
        # El volumen solo puede contener la release legacy y el grupo «mini» (siembra).
        self.assertEqual(sorted(x.name for x in self.volume.iterdir()),sorted([self.legacy,'mini']))
    def test_panel_csrf_and_notes(self):
        self.assertIn(b'Iniciar sesi',self.req('GET','/admin')[2])
        form=urllib.parse.urlencode({'password':PASSWORD})
        status,headers,_=self.req('POST','/admin/login',form,{'Content-Type':'application/x-www-form-urlencoded','Origin':self.base})
        self.assertEqual(status,303)
        cookie=headers['set-cookie'];self.assertIn('Secure',cookie);self.assertIn('HttpOnly',cookie)
        cookie=cookie.split(';')[0]
        _,_,panel=self.req('GET','/admin',headers={'Cookie':cookie})
        csrf=re.search(r'const csrf = "([a-f0-9]+)"',panel.decode()).group(1)
        fields=dict(version='0.2.0',commit='abcdef1',name='Panel release',notes='Panel notes')
        body,ct=multipart(fields,fixture_pe())
        h={'Content-Type':ct,'Cookie':cookie}
        self.assertEqual(self.req('POST','/admin/releases',body,h)[0],403)
        h.update({'X-CSRF-Token':csrf,'Origin':self.base})
        self.assertEqual(self.req('POST','/admin/releases',body,h)[0],201)
        h['Content-Type']='application/x-www-form-urlencoded'
        self.assertEqual(self.req('POST','/admin/releases/v0.2.0-abcdef1/notes',urllib.parse.urlencode({'name':'Updated','notes':'Updated notes'}),h)[0],200)
        self.assertEqual(self.latest()['notes'],'Updated notes')
        self.assertEqual(self.req('POST','/admin/logout',headers=h)[0],204)
        self.assertEqual(self.req('POST','/admin/releases/v0.2.0-abcdef1/notes',urllib.parse.urlencode({'name':'x','notes':'x'}),h)[0],401)
    def test_landing_without_stable_release(self):
        import shutil
        shutil.rmtree(self.volume/self.legacy)
        page=self.req('GET','/')[2]
        self.assertIn(b'Ver versiones disponibles',page)
        self.assertNotIn(b'/update/download/',page)
        self.assertEqual(self.req('GET','/update/latest.json')[0],404)
        self.assertEqual(self.publish(prerelease='true')[0],201)
        page=self.req('GET','/')[2]
        self.assertIn(b'Ver versiones disponibles',page)
        # Sin estable no se anuncia ninguna versión (ni las preliminares).
        self.assertNotIn(b'PRELIMINAR',page)
        self.assertEqual(self.req('GET','/update/latest.json')[0],404)

    def test_missing_credentials_legacy_readonly(self):
        self.stop();self.start(enabled=False)
        self.assertEqual(self.req('GET','/admin')[0],404)
        self.assertEqual(self.publish()[0],401)
        self.assertEqual(self.latest()['tag'],self.legacy)

if __name__=='__main__':unittest.main(verbosity=2)
