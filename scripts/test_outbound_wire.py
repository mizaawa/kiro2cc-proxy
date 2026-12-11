"""Run against a built kiro2cc-proxy. Requires Python 3.10+ and cryptography.
The only upstream is a loopback TLS fixture; no real accounts, hosts file or OS trust changes.
Usage: python scripts/test_outbound_wire.py path/to/kiro2cc-proxy [wire|sync-switch|scheduler|profiles|browser]
"""
import base64
import contextlib
from concurrent.futures import ThreadPoolExecutor
import datetime as dt
import http.server
import json
import os
from pathlib import Path
import secrets
import socket
import socketserver
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
import zlib

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

ROUTES = ('/v1/messages', '/cc/v1/messages', '/v1/chat/completions', '/v1/responses')
HOSTS = ['q.us-east-1.amazonaws.com', 'runtime.us-east-1.kiro.dev', 'codewhisperer.us-east-1.amazonaws.com', 'management.us-east-1.kiro.dev']
MODEL = 'claude-sonnet-4-6'
PROMPT = ' count ' * 1536
SCHEMA = {'type': 'object', 'properties': {'ok': {'type': 'boolean'}}, 'required': ['ok']}
IMAGE = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jhU8AAAAASUVORK5CYII='


def tls_context(root):
    now = dt.datetime.now(dt.timezone.utc)
    def issue(cn, issuer, public):
        return (x509.CertificateBuilder().subject_name(cn).issuer_name(issuer).public_key(public)
                .serial_number(x509.random_serial_number()).not_valid_before(now-dt.timedelta(days=1))
                .not_valid_after(now+dt.timedelta(days=1)))
    name = lambda s: x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, s)])
    ca, leaf = [rsa.generate_private_key(65537, 2048) for _ in range(2)]
    cn = name('temporary fixture CA')
    pem = serialization.Encoding.PEM
    (root/'ca.pem').write_bytes(issue(cn, cn, ca.public_key()).add_extension(
        x509.BasicConstraints(ca=True, path_length=0), critical=True).sign(ca, hashes.SHA256()).public_bytes(pem))
    (root/'server.pem').write_bytes(issue(name(HOSTS[0]), cn, leaf.public_key())
        .add_extension(x509.SubjectAlternativeName([x509.DNSName(h) for h in HOSTS]), False)
        .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), False)
        .sign(ca, hashes.SHA256()).public_bytes(pem))
    (root/'server.key').write_bytes(leaf.private_bytes(pem, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(root/'server.pem', root/'server.key')
    return tls


def frame(name, payload, kind='event'):
    pack = lambda n: struct.pack('>I', n)
    tag = {'event': ':event-type', 'exception': ':exception-type', 'error': ':error-code'}[kind]
    headers = b''.join(bytes([len(k)]) + k.encode() + b'\x07' + struct.pack('>H', len(v)) + v.encode()
                       for k, v in [(':message-type', kind), (tag, name)])
    data = json.dumps(payload).encode()
    pre = pack(16 + len(headers) + len(data)) + pack(len(headers))
    msg = pre + pack(zlib.crc32(pre)) + headers + data
    return msg + pack(zlib.crc32(msg))


def tool(name):
    return frame('toolUseEvent', {'name': name, 'toolUseId': 'fixture-call', 'input': '{"query":"wire"}', 'stop': True})


@contextlib.contextmanager
def fixture(exe, *, existing_key=False, **config_overrides):
    with tempfile.TemporaryDirectory(prefix='outbound-wire-') as temp:
        root = Path(temp); tls = tls_context(root)
        class State:
            mode = 'text'; rejected = set(); calls = []; models = []; mcp = 0
        s = State()
        class Upstream(http.server.BaseHTTPRequestHandler):
            def log_message(self, *args): pass
            def reply(self, data, status=200, mime='application/json', headers=None):
                if not isinstance(data, bytes): data = json.dumps(data).encode()
                self.send_response(status); self.send_header('Content-Type', mime)
                self.send_header('Content-Length', str(len(data))); self.send_header('Connection', 'close')
                for k, v in (headers or {}).items(): self.send_header(k,v)
                self.end_headers(); self.wfile.write(data)
            def do_GET(self):
                account=self.headers.get('Authorization','').removeprefix('Bearer fixture-')
                if 'getUsageLimits' in self.path and hasattr(s,'balances') and account in s.balances:
                    used,allow_overage=s.balances[account]
                    return self.reply({'subscriptionInfo':{'subscriptionTitle':'KIRO PRO'}, 'nextDateReset':time.time()+86400,
                        'overageConfiguration':{'overageEnabled':allow_overage},'usageBreakdownList':[{'resourceType':'CREDIT',
                        'usageLimit':100,'usageLimitWithPrecision':100,'currentUsage':used,'currentUsageWithPrecision':used}]})
                model = getattr(s,'models_by_account',{}).get(account,'claude-sonnet-4.6')
                self.reply({'models':[{'modelId':model}], 'usageBreakdownList':[]})
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers.get('Content-Length',0))) or b'{}')
                if 'conversationState' not in body and body.get('method') != 'tools/call': return self.do_GET()
                account = self.headers.get('Authorization','').removeprefix('Bearer fixture-')
                s.calls.append(account); mode = s.mode
                if account in s.rejected:
                    if mode == 'transport': self.close_connection = True; return
                    if mode == 'overload': return self.reply({'message':'busy'}, 503)
                    if mode == 'throttle_short': return self.reply({'reason':'USER_REQUEST_RATE_EXCEEDED'}, 429, headers={'Retry-After':'1'})
                    if mode == 'quota_rpc': return self.reply({'id':body.get('id','id'),'jsonrpc':'2.0','error':{'code':-32000,'data':{'reason':'MONTHLY_REQUEST_COUNT'}}})
                    if mode == 'throttle': return self.reply({'reason':'USER_REQUEST_RATE_EXCEEDED'}, 429, headers={'Retry-After':'45'})
                    if mode == 'bad_input': return self.reply({'message':'Invalid field MONTHLY_REQUEST_COUNT'}, 400)
                    if mode.startswith('quota_http_'): return self.reply({'error':{'reason':'MONTHLY_REQUEST_COUNT'}}, int(mode.split('_')[-1]))
                if body.get('method') == 'tools/call':
                    s.mcp += 1
                    return self.reply({'id':body['id'], 'jsonrpc':'2.0', 'result':{'content':[{
                        'type':'text','text':json.dumps({'results':[{'title':'fixture result','url':'https://example.invalid/search'}]})}]}})
                s.models.append(body)
                # Hold a generation after request admission to exercise a concurrent Admin PUT.
                if gate := getattr(s, 'gate', None):
                    gate[0].set()
                    if not gate[1].wait(10): return self.reply({'message':'fixture gate timeout'}, 500)
                text = frame('assistantResponseEvent', {'content':'{"ok":true}' if mode=='schema' else 'fixture-answer'})
                meter = frame('meteringEvent', {'usage':0.01, 'unit':'credit', 'cacheReadInputTokens':400, 'cacheCreationInputTokens':100})
                if mode=='no_cache_metering': meter = frame('meteringEvent', {'usage':0.01, 'unit':'credit'})
                quota = frame('ServiceQuotaExceededException', {'reason':'MONTHLY_REQUEST_COUNT'}, 'exception')
                if mode == 'quota_stream' and account in s.rejected: data = quota
                elif mode == 'quota_after_tool' and account in s.rejected: data = tool('lookup') + quota
                elif mode == 'quota_meta' and account in s.rejected: data = meter + frame('assistantResponseEvent',{'content':''}) + quota
                elif mode == 'quota_late' and account in s.rejected: data = text + quota
                elif mode == 'tool': data = tool('lookup') + meter
                elif mode == 'thinking': data = frame('reasoningContentEvent', {'text':'fixture-reasoning','signature':'fixture-sig'}) + text + meter
                elif mode in ('bridge','bridge_failure') and len(s.models)==1: data = tool('web_search') + meter
                elif mode=='bridge_failure': return self.reply({'message':'bad continuation'}, 400)
                elif mode in ('truncated','compact_truncated'): data = text + frame('ContentLengthExceededException', {}, 'exception') + meter
                elif mode=='late_error': data = text + frame('InternalServerError', {}, 'error') + meter
                elif mode=='late_exception': data = text + frame('InternalServerException', {}, 'exception') + meter
                elif mode=='partial_frame': data = text + meter[:-2]
                elif mode=='invalid_crc': data = text + meter[:-1]+bytes([meter[-1]^1])
                else: data = text + meter
                return self.reply(data, mime='application/vnd.amazon.eventstream')
        class Connect(socketserver.BaseRequestHandler):
            def handle(self):
                self.request.settimeout(8); data=b''
                while b'\r\n\r\n' not in data and len(data)<8192:
                    chunk=self.request.recv(1024)
                    if not chunk: return
                    data+=chunk
                fields=data.split(b'\r\n')[0].decode().split()
                if len(fields)!=3 or fields[0]!='CONNECT' or fields[1].split(':')[0] not in HOSTS:
                    self.request.sendall(b'HTTP/1.1 403 Forbidden\r\n\r\n'); return
                self.request.sendall(b'HTTP/1.1 200 Connection established\r\n\r\n')
                with tls.wrap_socket(self.request, server_side=True) as sock: Upstream(sock,self.client_address,self.server)
        with socketserver.ThreadingTCPServer(('127.0.0.1',0), Connect) as server:
            server.daemon_threads=True; threading.Thread(target=server.serve_forever,daemon=True).start()
            with socket.socket() as sock: sock.bind(('127.0.0.1',0)); port=sock.getsockname()[1]
            admin=secrets.token_hex(20); proxy=f'http://127.0.0.1:{server.server_address[1]}'
            config={'adminPsw':admin,'host':'127.0.0.1','port':port,'proxyUrl':proxy,'tlsBackend':'rustls','region':'us-east-1',
                    'clientTokenPassthrough':True,'loadBalancingMode':'priority','forwardSuggestionMode':False, **config_overrides}
            (root/'config.json').write_text(json.dumps(config)); (root/'creds.json').write_text(json.dumps([{
                'id':i,'priority':i,'authMethod':'social','accessToken':f'fixture-{i}','refreshToken':f'fixture-{i}',
                'expiresAt':(dt.datetime.now(dt.timezone.utc)+dt.timedelta(days=3)).isoformat(),
                'machineId':str(i)*64,'subscriptionTitle':'KIRO PRO','thinkingAdaptive':True} for i in (1,2)]))
            if existing_key:
                s.legacy_key = secrets.token_hex(24)
                (root/'api_keys.json').write_text(json.dumps([{'id':7,'key':s.legacy_key,'name':'pre-upgrade',
                    'createdAt':dt.datetime.now(dt.timezone.utc).isoformat(),
                    **({'cacheProfileId':existing_key} if isinstance(existing_key,str) else {})}]))
            s.origin=f'http://127.0.0.1:{port}'; s.admin_password=admin
            env={k:v for k,v in os.environ.items() if not k.startswith(('KIRO_','CREDENTIAL_','GH_','GITHUB_'))}
            env.update(SSL_CERT_FILE=str(root/'ca.pem'), HTTP_PROXY=proxy, HTTPS_PROXY=proxy, NO_PROXY='127.0.0.1,localhost',RUST_LOG='warn')
            opener=urllib.request.build_opener(urllib.request.ProxyHandler({}))
            def request(path, body=None, key=admin, method=None, headers=None):
                req=urllib.request.Request(f'http://127.0.0.1:{port}'+path,
                    data=None if body is None else json.dumps(body).encode(), method=method,
                    headers={'x-api-key':key,'content-type':'application/json',**(headers or {})})
                try: reply=opener.open(req,timeout=25)
                except urllib.error.HTTPError as error: reply=error
                with reply: return reply.status, reply.read().decode(), reply.headers
            def admin_call(path, body=None, method=None):
                status, raw, _ = request('/api/admin/'+path,body,method=method)
                assert 200 <= status < 300,(path,status); return json.loads(raw) if raw else None
            s.admin=admin_call; s.request=request
            with (root/'fixture.log').open('wb') as log:
                proc=None
                def start():
                    nonlocal proc
                    proc=subprocess.Popen([str(exe),'--config',str(root/'config.json'),'--credentials',str(root/'creds.json')],
                                          cwd=root,env=env,stdout=log,stderr=subprocess.STDOUT)
                    for _ in range(100):
                        if proc.poll() is not None: raise RuntimeError('fixture server exited')
                        try: admin_call('changelog'); return
                        except OSError: time.sleep(.1)
                    raise RuntimeError('fixture server not ready')
                def stop():
                    if proc is not None and proc.poll() is None: proc.terminate(); proc.wait(10)
                def restart():
                    stop(); start()
                s.restart=restart
                try:
                    start()
                    key=admin_call('api-keys',{'name':'outbound fixture'}); s.key=key['key']; s.key_id=key['id']
                    s.bound=admin_call('api-keys',{'name':'bound fixture','boundCredentialIds':[1]})['key']; yield s
                finally: stop(); server.shutdown()


def make_body(route, mode, stream, include_usage=True):
    chat, resp = route == ROUTES[2], route == ROUTES[3]
    prompt = ('[SUGGESTION MODE: fixture]' if mode=='suggestion' else
              'Perform a web search for the query: wire' if mode=='direct_search' else PROMPT)
    msgs = [{'role':'user','content':prompt}]
    body = {'model':MODEL}
    if stream is not None: body['stream']=stream
    if mode in ('tool','tool_result','bridge','bridge_failure','direct_search'):
        name = 'web_search' if mode in ('bridge','bridge_failure','direct_search') else 'lookup'
        fn={'name':name,'description':'fixture','parameters':{'type':'object','properties':{}}}
        body['tools'] = ([{'type':'function','function':fn}] if chat else [{'type':'function',**fn}] if resp else
                         [{'type':'web_search_20250305','name':name,'max_uses':2}] if name=='web_search' else
                         [{'name':name,'description':'fixture','input_schema':fn['parameters']}])
    if mode=='tool_result':
        if chat: msgs.extend([{'role':'assistant','tool_calls':[{'type':'function','id':'prior','function':{'name':'lookup','arguments':'{}'}}]},
                              {'role':'tool','tool_call_id':'prior','content':'fixture-history-result'}])
        elif resp: msgs.extend([{'type':'function_call','call_id':'prior','name':'lookup','arguments':'{}'},
                                {'type':'function_call_output','call_id':'prior','output':'fixture-history-result'}])
        else: msgs.extend([{'role':'assistant','content':[{'type':'tool_use','id':'prior','name':'lookup','input':{}}]},
                           {'role':'user','content':[{'type':'tool_result','tool_use_id':'prior','content':'fixture-history-result'}]}])
    if mode=='image':
        url='data:image/png;base64,'+IMAGE
        msgs[0]['content']=[{'type':'input_text' if resp else 'text','text':prompt},
            {'type':'image_url','image_url':{'url':url}} if chat else {'type':'input_image','image_url':url} if resp else
            {'type':'image','source':{'type':'base64','media_type':'image/png','data':IMAGE}}]
    if mode=='thinking':
        if chat: body['reasoning_effort']='high'
        elif resp: body['reasoning']={'effort':'high'}
        else: body['thinking']={'type':'enabled','budget_tokens':1024}
    if mode=='schema':
        fmt={'type':'json_schema','name':'fixture','schema':SCHEMA,'strict':True}
        if chat: body['response_format']={'type':'json_schema','json_schema':{k:v for k,v in fmt.items() if k!='type'}}
        elif resp: body['text']={'format':fmt}
        else: body['output_config']={'format':{'type':'json_schema','schema':SCHEMA}}
    if mode.startswith('compact'): msgs.append({'type':'compaction_trigger'})
    body['input' if resp else 'messages']=msgs
    if chat and stream: body['stream_options']={'include_usage':include_usage}
    if not (resp or chat): body['max_tokens']=4096
    return body


def visible_text(route, raw, stream):
    if not stream:
        obj=json.loads(raw)
        if route==ROUTES[2]: return obj['choices'][0]['message']['content']
        if route==ROUTES[3]: return ''.join(c.get('text','') for i in obj['output'] for c in i.get('content',[]))
        return ''.join(block.get('text','') for block in obj['content'])
    events=[json.loads(line[5:]) for line in raw.splitlines() if line.startswith('data:') and line[5:].strip()!='[DONE]']
    if route==ROUTES[2]: return ''.join(c.get('delta',{}).get('content','') for e in events for c in e.get('choices',[]))
    if route==ROUTES[3]: return ''.join(e['delta'] for e in events if e.get('type')=='response.output_text.delta')
    return ''.join(e['delta']['text'] for e in events if e.get('delta',{}).get('type')=='text_delta')


def check_wire(s, route, mode, stream, enabled, include=True, zero=False, key=None):
    s.calls.clear(); s.models.clear(); s.mcp=0; s.mode=mode
    chat, resp = route==ROUTES[2], route==ROUTES[3]
    status, raw, _=s.request(route,make_body(route,mode,stream,include),key or s.key,
                              headers={'x-web-search-mode':'model'} if mode.startswith('bridge') else None)
    events=([json.loads(line[5:]) for line in raw.splitlines() if line.startswith('data:') and line[5:].strip()!='[DONE]']
            if stream and status==200 else [])
    if mode in ('late_error','late_exception','partial_frame','invalid_crc','bridge_failure'):
        if stream:
            assert status==200 and any('error' in e or e.get('type')=='error' for e in events), (status,raw[-400:])
            assert not any(e.get('type') in ('response.completed','response.incomplete','message_stop','message_delta') or e.get('usage') for e in events)
        else: assert status>=400 and 'usage' not in json.loads(raw),(status,raw[-300:])
        if mode=='bridge_failure': assert len(s.models)==2 and s.mcp==1
        return
    assert status==200,(status,raw[-220:]); assert not any('error' in e for e in events)
    assert len(s.models)==(0 if mode in ('suggestion','direct_search') else 2 if mode=='bridge' else 1),len(s.models)
    assert s.mcp==int(mode in ('bridge','direct_search'))
    if mode=='image': assert IMAGE in json.dumps(s.models[0]), 'image bytes did not reach upstream'
    if mode=='tool_result': assert 'fixture-history-result' in json.dumps(s.models[0])
    if mode=='thinking': assert 'fixture-reasoning' in raw, 'no reasoning block'
    if mode=='tool': assert 'lookup' in raw and 'fixture-call' in raw
    if mode=='bridge': assert 'fixture result' in json.dumps(s.models[-1]) and visible_text(route,raw,stream)=='fixture-answer'
    if mode=='direct_search': assert 'fixture result' in raw
    truncated=mode in ('truncated','compact_truncated'); body=None if stream else json.loads(raw)
    if chat:
        choices=[c for e in events for c in e['choices']] if stream else body['choices']
        assert choices[-1]['finish_reason']==('length' if truncated else 'tool_calls' if mode=='tool' else 'stop')
        if mode=='schema': assert json.loads(''.join(c['delta'].get('content','') for c in choices) if stream else choices[0]['message']['content'])=={'ok':True}
        if stream:
            assert raw.count('data: [DONE]')==1
            if not include: assert all(e.get('usage') is None for e in events); return
            assert events[-1]['choices']==[] and all(e.get('usage') is None for e in events[:-1])
        usages=[events[-1]['usage'] if stream else body['usage']]
    elif resp:
        expected='incomplete' if truncated else 'completed'
        if stream: assert events[-1]['type']=='response.'+expected,events[-1]['type']
        obj=events[-1]['response'] if stream else body
        assert obj['status']==expected
        if truncated: assert obj['incomplete_details']['reason']=='max_output_tokens'
        if mode.startswith('compact'):
            assert len(obj['output'])==1 and obj['output'][0]['type']=='compaction'
            assert base64.b64decode(obj['output'][0]['encrypted_content']).decode()=='fixture-answer'
        if mode=='schema': assert json.loads(obj['output'][0]['content'][0]['text'])=={'ok':True}
        usages=[obj['usage']]
    else:
        if stream:
            assert events[-1]['type']=='message_stop'
            delta=next(e for e in events if e['type']=='message_delta'); stop=delta['delta']['stop_reason']
            usages=[next(e['message']['usage'] for e in events if e['type']=='message_start'),delta['usage']]
        else: stop=body['stop_reason']; usages=[body['usage']]
        assert stop==('max_tokens' if truncated else 'tool_use' if mode=='tool' else 'end_turn')
        if mode=='schema': assert json.loads(''.join(e['delta']['text'] for e in events if e.get('delta',{}).get('type')=='text_delta') if stream else body['content'][0]['text'])=={'ok':True}
    read,write=(0,0) if zero or mode in ('suggestion','direct_search') else (250,250) if enabled else (400,100)
    if chat or resp:
        usage=usages[-1]; prefix='prompt' if chat else 'input'; total=usage[prefix+'_tokens']
        details=usage[prefix+'_tokens_details']
        assert (details['cached_tokens'],details['cache_write_tokens'])==(read,write),usage
        output=usage['completion_tokens' if chat else 'output_tokens']
        assert usage['total_tokens']==total+output and total>=read+write,usage
        assert not any(k.startswith(('cache_creation', 'cache_write')) for k in usage),usage
    else:
        for i,u in enumerate(usages):
            r,w=u['cache_read_input_tokens'],u['cache_creation_input_tokens']; tier=u['cache_creation']
            assert tier['ephemeral_5m_input_tokens']+tier['ephemeral_1h_input_tokens']==w
            # Simulated writes are always 1h; passthrough keeps the upstream's own (5m) tier.
            assert tier['ephemeral_1h_input_tokens' if enabled else 'ephemeral_5m_input_tokens']==w,u
            if i==len(usages)-1 or mode in ('direct_search','suggestion'): assert (r,w)==(read,write),u
        if zero and not stream:
            assert (r,w,tier['ephemeral_5m_input_tokens'],tier['ephemeral_1h_input_tokens'])==(0,0,0,0),u
        total=u['input_tokens']+r+w; output=u['output_tokens']
    assert (total==0)==(mode=='suggestion'),total
    return total, output


def profile_input(name, zero_sync, read='50', write='100', inflation=100):
    return {'name':name, 'zeroCacheOnNonStream':zero_sync, 'inflationPercent':inflation,
            'rules':[{'readPercent':read,'writePercent':write,'inflationPercent':None,'weight':1}]}


def ensure_profile(s, body):
    for p in s.admin('cache-profiles')['profiles']:
        if p['name']==body['name']:
            return s.admin('cache-profiles/'+p['id'],body,'PUT')['id']
    return s.admin('cache-profiles',body)['id']


def set_cache(s, enabled, zero_sync):
    """Bind a simulated profile or explicitly unbind the fixture key (passthrough)."""
    pid=ensure_profile(s,profile_input('sync-zero' if zero_sync else 'half',zero_sync)) if enabled else None
    s.admin(f'api-keys/{s.key_id}',{'cacheProfileId':pid},'PUT')
    return pid


def wire_suite(s, run):
    totals={}; outputs={}
    # Unbound, then all four combinations on a *bound* profile, not just the default mode.
    cases=[(False,False, False,False)]+[(False,True,e,z) for e in (False,True) for z in (False,True)]
    cases.extend([(True,False,False,False),(True,True,True,False)])
    for site,bound,enabled,zero_sync in cases:
        s.admin('config/outbound-sync-zero',{'enabled':site},'PUT')
        pid=None
        if bound:
            p=profile_input(f'profile-{int(enabled)}-{int(zero_sync)}',zero_sync)
            pid=ensure_profile(s,{**p,'simulateCache':enabled})
        s.admin(f'api-keys/{s.key_id}',{'cacheProfileId':pid},'PUT')
        for route in ROUTES:
            modes=['text','thinking','tool','tool_result','schema','image','direct_search','suggestion','truncated',
                   'late_error','late_exception','partial_frame','invalid_crc']
            if route==ROUTES[3]: modes+=['compact','compact_truncated']
            if route in ROUTES[:2]: modes+=['bridge','bridge_failure']
            transports=[(None,True),(False,True),(True,True)]
            if route==ROUTES[2]: transports.append((True,False))
            for mode in modes:
                for stream,include in transports:
                    def test():
                        pair=check_wire(s,route,mode,stream,enabled,include,zero=(site or zero_sync) and not stream)
                        if pair is not None:
                            total,output=pair
                            assert total==totals.setdefault((route,mode),total), 'input changed with switch/transport'
                            assert output==outputs.setdefault((route,mode,bool(stream)),output), 'output changed with switch'
                    run((site,bound,enabled,zero_sync,route,mode,'default' if stream is None else 'SSE' if stream else 'JSON',include),test)

    s.admin('config/outbound-sync-zero',{'enabled':False},'PUT')
    # Passthrough is NOT a 0/0 split. Verify a 0/0 profile on every wire format.
    s.admin(f'api-keys/{s.key_id}',{'cacheProfileId':ensure_profile(s,profile_input('zero',False,'0','0',140))},'PUT')
    for route in ROUTES:
        for stream in (False,True):
            def zero():
                assert check_wire(s,route,'text',stream,True,zero=True)==(totals[(route,'text')],outputs[(route,'text',stream)])
            run(('0/0',route,stream),zero)
    for route in ROUTES[:2]:
        def count():
            s.calls.clear(); status,raw,_=s.request(route+'/count_tokens',make_body(route,'text',False),s.key)
            assert status==200 and json.loads(raw)['input_tokens']>0 and not s.calls
        run(('count only',route),count)


def sync_switch_suite(s, run):
    # The fixture sends 400 actual reads + 100 actual writes. Matching totals on a zero-only
    # upstream would not catch ignored config, lost prompt tokens, or rewritten local records.
    def lifecycle(route):
        half=set_cache(s,True,False)
        baseline=check_wire(s,route,'text',False,True)
        stream_baseline=check_wire(s,route,'text',True,True)
        zero=set_cache(s,True,True)
        for stream in (None,False,True):
            pair=check_wire(s,route,'text',stream,True,zero=not stream)
            assert pair==(stream_baseline if stream else baseline), (pair,baseline)
            record=s.admin(f'api-keys/{s.key_id}/usage/records?page_size=1')['records'][0]
            assert (record['cacheReadInputTokens'],record['cacheCreationInputTokens'])==(400,100),record
            assert record['isStream']==bool(stream) and record['inputTokens']==pair[0],record
            displayed=record['outboundCache']; r,w=(250,250) if stream else (0,0)
            assert (displayed['inputTokens'],displayed['cacheReadInputTokens'],displayed['cacheCreationInputTokens'])==(pair[0]-r-w,r,w),displayed
            assert (displayed['cacheCreation5mInputTokens'],displayed['cacheCreation1hInputTokens'])==(0,w),displayed
        profiles=s.admin('cache-profiles')['profiles']
        s.restart()
        assert s.admin('cache-profiles')['profiles']==profiles
        key=next(k for k in s.admin('api-keys') if k['id']==s.key_id)
        assert key['cacheProfileId']==zero,key
        assert check_wire(s,route,'text',None,True,zero=True)==baseline
        assert check_wire(s,route,'text',True,True)==stream_baseline
        s.admin(f'api-keys/{s.key_id}',{'cacheProfileId':half},'PUT')
        assert check_wire(s,route,'text',False,True)==baseline
        set_cache(s,False,False)
        assert check_wire(s,route,'text',False,False)==baseline
    for route in ROUTES: run(('profile persistence/ledger/restore',route),lambda: lifecycle(route))

    def two_keys():
        # Keys resolve their own profile: one key simulating must not leak into a passthrough key.
        pid=set_cache(s,True,False)
        other=s.admin('api-keys',{'name':'passthrough fixture'})
        assert 'cacheProfileId' not in other, other
        for route in ROUTES:
            for stream in (False,True):
                key=s.key
                try:
                    s.key=other['key']; check_wire(s,route,'text',stream,False)
                finally:
                    s.key=key
                check_wire(s,route,'text',stream,True)
        # Deleting the profile switches its keys to passthrough on the very next request.
        s.admin('cache-profiles/'+pid,method='DELETE')
        key=next(k for k in s.admin('api-keys') if k['id']==s.key_id)
        assert 'cacheProfileId' not in key, key
        for route in ROUTES: check_wire(s,route,'text',True,False)
    run(('per-key isolation / delete resets',),two_keys)

    # Change the same profile via the UI's PATCH while an admitted request is blocked upstream.
    # Keep the same 50/100 split as check_wire, but give this profile its own structure.
    hot=profile_input('hot',False); hot['rules'][0]['weight']=3
    hot_id=ensure_profile(s,hot); path='cache-profiles/'+hot_id
    s.admin(f'api-keys/{s.key_id}',{'cacheProfileId':hot_id},'PUT')
    def hot_change(route,before,after,stream):
        s.admin(path,{'zeroCacheOnNonStream':before},'PATCH'); entered=threading.Event(); resume=threading.Event()
        with ThreadPoolExecutor(max_workers=1) as worker:
            s.gate=(entered,resume)
            try:
                result=worker.submit(check_wire,s,route,'text',stream,True,True,before and not stream)
                assert entered.wait(5), 'upstream was not reached'
                s.admin(path,{'zeroCacheOnNonStream':after},'PATCH')
            finally:
                resume.set(); s.gate=None
            prior=result.result()
        assert check_wire(s,route,'text',stream,True,zero=after and not stream)==prior
    for route in ROUTES:
        for before,after in [(False,True),(True,False)]:
            for stream in (False,True): run(('in flight',route,before,after,stream),lambda: hot_change(route,before,after,stream))


def migration_suite(exe, run):
    # A key that was already present BEFORE the upgrade, vs a new, unbound key.
    for simulate in (False,True):
        for zero_sync in (False,True):
            config=profile_input('legacy',zero_sync); config['enabled']=simulate
            with fixture(exe,existing_key=True,outboundCacheSimulation=config) as s:
                for route in ROUTES:
                    def test():
                        for stream in (None,False,True):
                            check_wire(s,route,'text',stream,simulate,zero=zero_sync and not stream,key=s.legacy_key)
                            check_wire(s,route,'text',stream,False)
                    run(('migration',simulate,zero_sync,route),test)
                def restart():
                    s.restart(); keys={k['id']:k for k in s.admin('api-keys')}
                    assert keys[7].get('cacheProfileId')==('default' if simulate or zero_sync else None)
                    assert not keys[s.key_id].get('cacheProfileId')
                    check_wire(s,ROUTES[0],'text',None,simulate,zero=zero_sync,key=s.legacy_key)
                    check_wire(s,ROUTES[0],'text',True,simulate,key=s.legacy_key)
                run(('migration restart',simulate,zero_sync),restart)


def profile_switch_suite(exe,run):
    # Actual 3.7.0 on-disk shape: no simulateCache field. Never adopt unrelated passthrough keys.
    v370={'id':'cp-v370',**profile_input('already saved', True)}
    with fixture(exe,existing_key=v370['id'],outboundCacheProfiles=[v370]) as s:
        for route in ROUTES:
            def upgrade():
                for stream in (None,False,True):
                    check_wire(s,route,'text',stream,True,zero=not stream,key=s.legacy_key)
                    check_wire(s,route,'text',stream,False)
            run(('3.7.0 bound vs unbound',route),upgrade)
    with fixture(exe) as s:
        pid=set_cache(s,True,False); path='cache-profiles/'+pid
        other=s.admin('api-keys',{'name':'other fixture'})['key']
        def change():
            before=next(p for p in s.admin('cache-profiles')['profiles'] if p['id']==pid)
            changed=s.admin(path,{'zeroCacheOnNonStream':True},'PATCH')
            assert changed=={**before,'zeroCacheOnNonStream':True}
            # Confirm missing/extra fields cannot clobber other settings.
            for bad in ({},{'zeroCacheOnNonStream':False,'rules':[]},{'zeroCacheOnNonStream':'true'},
                        {'simulateCache':False,'zeroCacheOnNonStream':True}, {'simulateCache':None}):
                code,_,_=s.request('/api/admin/'+path,bad,method='PATCH'); assert 400<=code<500, code
            assert next(p for p in s.admin('cache-profiles')['profiles'] if p['id']==pid)==changed
        run(('immediate patch / unchanged rules',),change)
        for route in ROUTES:
            def isolated():
                for stream in (None,False,True):
                    check_wire(s,route,'text',stream,True,zero=not stream)
                    check_wire(s,route,'text',stream,False,key=other)
            run(('patch scope',route),isolated)
        def restore():
            s.restart(); check_wire(s,ROUTES[2],'text',None,True,zero=True)
            s.admin(path,{'zeroCacheOnNonStream':False},'PATCH'); check_wire(s,ROUTES[2],'text',False,True)
            # Rejected duplicate cannot silently change the active profile.
            ensure_profile(s,profile_input('distinct zero-sync',True))
            status,_,_=s.request('/api/admin/'+path,{'zeroCacheOnNonStream':True},method='PATCH'); assert status==400,status
            check_wire(s,ROUTES[0],'text',False,True)
        run(('restart / restore / rejected duplicate',),restore)
        for simulate,zero in [(False,False),(False,True),(True,False)]:
            def switches():
                # Switch off zero before enabling simulation to avoid the intentional duplicate above.
                if not zero: s.admin(path,{'zeroCacheOnNonStream':False},'PATCH')
                s.admin(path,{'simulateCache':simulate},'PATCH')
                if zero: s.admin(path,{'zeroCacheOnNonStream':True},'PATCH')
                s.restart()
                for route in ROUTES:
                    for stream in (None,False,True):
                        check_wire(s,route,'text',stream,simulate,zero=zero and not stream)
            run(('independent saved switches',simulate,zero),switches)


def global_switch_suite(exe, run):
    setting='config/outbound-sync-zero'
    with fixture(exe) as s:
        pid=set_cache(s,True,False); profile='cache-profiles/'+pid
        baseline={route:check_wire(s,route,'text',False,True) for route in ROUTES}
        def parameter_save():
            s.admin(profile,{'zeroCacheOnNonStream':True},'PATCH')
            s.admin(profile,{'simulateCache':False},'PATCH')
            params=profile_input('renamed profile',False); del params['zeroCacheOnNonStream']
            result=s.admin(profile,params,'PUT')
            assert result['zeroCacheOnNonStream'] and not result['simulateCache'],result
            s.restart()
            for route in ROUTES:
                assert check_wire(s,route,'text',False,False,zero=True)==baseline[route]
                check_wire(s,route,'text',True,False)
            # Explicit booleans in full PUT remain compatible with older integrations.
            s.admin(profile,{**params,'simulateCache':True,'zeroCacheOnNonStream':False},'PUT')
        run(('parameter-only PUT preserves independent switches',),parameter_save)
        def configure():
            assert s.admin(setting)=={'enabled':False}
            assert s.admin(setting,{'enabled':True},'PUT')=={'enabled':True}
            for bad in ({},{'enabled':'true'},{'enabled':False,'cachedTokens':12}):
                status,_,_=s.request('/api/admin/'+setting,bad,method='PUT'); assert 400<=status<500,status
            s.restart(); assert s.admin(setting)=={'enabled':True}
        run(('global persists; rejected settings do not clear it',),configure)
        # Passthrough, simulated, and a key with its own sync override, in the same server.
        own=s.admin('api-keys',{'name':'own override','cacheProfileId':ensure_profile(s,profile_input('own',True))})['key']
        for site in (True,False):
            s.admin(setting,{'enabled':site},'PUT')
            for route in ROUTES:
                for key,sim,local in ((s.bound,False,False),(s.key,True,False),(own,True,True)):
                    def verify():
                        for stream in (None,False,True):
                            pair=check_wire(s,route,'text',stream,sim,zero=(site or local) and not stream,key=key)
                            if not stream: assert pair==baseline[route],pair
                        if site and key==s.key:
                            check_wire(s,route,'text',False,sim,zero=True)
                            rec=s.admin(f'api-keys/{s.key_id}/usage/records?page_size=1')['records'][0]
                            assert (rec['cacheReadInputTokens'],rec['cacheCreationInputTokens'])==(400,100)
                            assert (rec['outboundCache']['cacheReadInputTokens'],rec['outboundCache']['cacheCreationInputTokens'])==(0,0)
                    run(('global priority',site,sim,local,route),verify)
        for route in ROUTES:
            for before in (False,True):
                def in_flight():
                    s.admin(setting,{'enabled':before},'PUT')
                    entered,resume=threading.Event(),threading.Event()
                    with ThreadPoolExecutor(max_workers=1) as pool:
                        s.gate=(entered,resume)
                        try:
                            pending=pool.submit(check_wire,s,route,'text',None,True,True,before)
                            assert entered.wait(5)
                            s.admin(setting,{'enabled':not before},'PUT')
                        finally: resume.set(); s.gate=None
                        assert pending.result()==baseline[route]
                    assert check_wire(s,route,'text',None,True,zero=not before)==baseline[route]
                run(('global in-flight snapshot',route,before),in_flight)


def fallback_suite(exe, run):
    # No cache counters from the upstream: exercise the actual breakpoint ledger and
    # display scaling. A cold sync write must remain available to a later warm request.
    for route in ROUTES:
        with fixture(exe,promptCacheAccounting=True,promptCacheMinTokens=1,clientTokenPassthrough=False) as s:
            def test():
                # Non-streaming requests below, so a zero-sync profile reports 0/0 like the old switch.
                s.mode='no_cache_metering'; set_cache(s,True,True)
                b=make_body(route,'text',None)
                if route in ROUTES[:2]:
                    b['messages'][0]['content']=[{'type':'text','text':PROMPT,
                        'cache_control':{'type':'ephemeral','ttl':'1h'}}]
                def usage():
                    status,raw,_=s.request(route,b,s.key); assert status==200 and visible_text(route,raw,False)=='fixture-answer'
                    u=json.loads(raw)['usage']
                    record=s.admin(f'api-keys/{s.key_id}/usage/records?page_size=1')['records'][0]
                    if route in ROUTES[:2]:
                        read=u['cache_read_input_tokens']; write=u['cache_creation_input_tokens']
                        assert sum(u['cache_creation'].values())==write
                        return (u['input_tokens']+read+write,u['output_tokens']),read,write,record
                    prefix='prompt' if route==ROUTES[2] else 'input'; output='completion_tokens' if prefix=='prompt' else 'output_tokens'
                    return (u[prefix+'_tokens'],u[output]),u[prefix+'_tokens_details']['cached_tokens'],u[prefix+'_tokens_details']['cache_write_tokens'],record
                cold,r,w,record=usage()
                assert record['outboundCache']['inputTokens']==cold[0] and record['outboundCache']['cacheCreationInputTokens']==0,record
                assert (r,w)==(0,0) and record['cacheCreationInputTokens']>0 and 0<cold[0]<record['inputTokens'],(cold,r,w,record)
                warm,r,w,rec=usage()
                assert warm==cold and (r,w)==(0,0) and rec['cacheReadInputTokens']>0,(warm,r,w,rec)
                set_cache(s,False,False)
                restored,r,w,rec=usage()
                assert restored==cold and r>0 and w==0 and rec['cacheReadInputTokens']>0,(restored,r,w,rec)
            run(('no upstream cache fields / cold write / warm hit / scaled display',route),test)


def scheduler_suite(s, run):
    # Quota cases start with a fresh process below. A distinct credential is never selected outside a bound key.
    def account(): return next(e for e in s.admin('credentials')['credentials'] if e['id']==1)
    for route in ROUTES:
        for stream in (False,True):
            def test():
                # A warm-up explicitly binds the session to A, independent of balanced/current selection.
                s.admin('credentials/1/disabled',{'disabled':False}); s.mode='text'; s.rejected=set()
                body=make_body(route,'text',stream); headers={'x-session-id':'98892a76-23b5-492d-a398-409607caacf7'}
                assert s.request(route,body,s.bound,headers=headers)[0]==200
                s.calls.clear(); s.mode='quota_stream'; s.rejected={'1'}
                status,raw,_=s.request(route,body,s.key,headers=headers)
                assert status==200 and visible_text(route,raw,stream)=='fixture-answer' and s.calls==['1','2'],(status,s.calls,raw[-160:])
                assert account()['disabledReason']=='quota_exceeded'
                s.calls.clear(); assert s.request(route,body,s.bound,headers=headers)[0]==402 and not s.calls
            run(('early quota',route,stream),test)
    route=ROUTES[0]; body=make_body(route,'text',False)
    for mode in ('quota_http_400','quota_http_402','quota_http_403','quota_http_429','quota_late','bad_input','transport','overload','throttle'):
        def test():
            s.admin('credentials/1/disabled',{'disabled':False}); s.admin('credentials/2/disabled',{'disabled':True}); s.rejected=set(); s.mode='text'
            hdr={'x-session-id':'5eaf29ed-0097-47e1-909e-bfe388d56147'}; assert s.request(route,body,s.key,headers=hdr)[0]==200
            s.admin('credentials/2/disabled',{'disabled':False}); s.mode=mode; s.calls.clear(); s.rejected={'1'}
            status,raw,_=s.request(route,body,s.key,headers=hdr)
            if mode=='bad_input': assert status>=400 and s.calls==['1'] and not account()['disabled']; return
            if mode=='quota_late': assert status>=400 and s.calls==['1'] and account()['disabled']; return
            assert status==200 and s.calls==['1','2'],(status,s.calls)
            assert account()['disabled']==mode.startswith('quota_http_'), account()
            if mode=='throttle':
                assert account()['cooldownSeconds']>0 and not account()['isCurrent'],account()
                s.calls.clear(); status,raw,h=s.request(ROUTES[2],make_body(ROUTES[2],'text',True),s.bound)
                assert status==429 and int(h['Retry-After'])>0 and not s.calls, (status,s.calls,h)
        run(('scheduler',mode),test)

    # Direct search goes through the same scheduler but upstream speaks JSON-RPC, not EventStream.
    for route in ROUTES:
        for stream in (False,True):
            def mcp():
                s.admin('credentials/1/disabled',{'disabled':False}); s.admin('credentials/2/disabled',{'disabled':True}); s.mode='text'; s.rejected=set()
                b=make_body(route,'direct_search',stream); assert s.request(route,b,s.key)[0]==200
                s.admin('credentials/2/disabled',{'disabled':False}); s.rejected={'1','2'}; s.mode='quota_rpc'; s.calls.clear()
                status,raw,_=s.request(route,b,s.key)
                assert status==402 and sorted(s.calls)==['1','2'] and 'usage' not in json.loads(raw),(status,s.calls)
                s.calls.clear(); assert s.request(route,b,s.bound)[0]==402 and not s.calls
                s.admin('credentials/2/disabled',{'disabled':False})
            run(('MCP RPC quota',route,stream),mcp)
    def quota_prelude():
        # A tool frame is just as irreversible as a text frame.
        s.admin('credentials/1/disabled',{'disabled':False}); s.mode='quota_after_tool'; s.rejected={'1'}; s.calls.clear()
        status,raw,_=s.request(ROUTES[0],make_body(ROUTES[0],'tool',True),s.bound)
        assert status==200 and 'fixture-call' in raw and 'quota_exceeded_error' in raw and 'event: error' in raw and 'event: message_stop' not in raw
        assert s.calls==['1'] and account()['disabledReason']=='quota_exceeded'
        s.admin('credentials/1/disabled',{'disabled':False}); s.rejected={'1'}; s.mode='quota_meta'; s.calls.clear()
        status,raw,_=s.request(ROUTES[0],make_body(ROUTES[0],'text',False),s.bound)
        assert status==402 and s.calls==['1'] and account()['disabledReason']=='quota_exceeded'
    run(('metadata vs tool admission',),quota_prelude)
    def recover():
        s.admin('credentials/1/disabled',{'disabled':False}); s.rejected={'1'}; s.mode='throttle_short'; s.calls.clear()
        b=make_body(ROUTES[0],'text',False); status,_,h=s.request(ROUTES[0],b,s.bound)
        assert status==429 and 1<=int(h['Retry-After'])<=2 and s.calls==['1']*3 and not account()['disabled'],(status,s.calls,h)
        s.mode='text'; time.sleep(1.2); s.calls.clear(); assert s.request(ROUTES[0],b,s.bound)[0]==200 and s.calls==['1']
    run(('cooldown expires',),recover)
    def rpm():
        s.admin('credentials/1',{'maxRpm':1},'PUT'); s.rejected=set(); s.mode='text'; s.calls.clear()
        b=make_body(ROUTES[0],'text',False); status,_,h=s.request(ROUTES[0],b,s.bound)
        assert status==429 and int(h['Retry-After'])>0 and not s.calls,(status,s.calls,h)
        s.admin('credentials/1',{'maxRpm':0},'PUT'); assert s.request(ROUTES[0],b,s.bound)[0]==200 and s.calls==['1']
    run(('hot RPM limit',),rpm)


def policy_suite(exe,run):
    with fixture(exe) as s:
        def floor():
            s.balances={'1':(95,False),'2':(20,False)}
            s.admin('credentials/1',{'reserveCredits':10},'PUT')
            b=make_body(ROUTES[0],'text',False); status,_,_=s.request(ROUTES[0],b,s.key)
            assert status==200 and s.calls==['2'],(status,s.calls)
            entries=s.admin('credentials')['credentials']; assert next(e for e in entries if e['id']==1)['disabledReason']=='quota_limit_reached'
            s.calls.clear(); assert s.request(ROUTES[0],b,s.bound)[0]==402 and not s.calls
        run(('reserve floor before generation',),floor)
    with fixture(exe) as s:
        def balance():
            s.balances={'1':(100,False),'2':(140,True)}
            for i in (1,2): s.admin(f'credentials/{i}/balance')
            a,b=sorted(s.admin('credentials')['credentials'],key=lambda e:e['id'])
            assert a['disabledReason']=='quota_exceeded' and not a['isCurrent'] and not b['disabled'], (a['disabled'],b['disabled'])
            body=make_body(ROUTES[3],'text',False); assert s.request(ROUTES[3],body,s.key)[0]==200 and s.calls==['2']
        run(('confirmed exhaustion vs overage',),balance)
    with fixture(exe) as s:
        def model_filter():
            s.models_by_account={'1':'claude-sonnet-4.6','2':'other-model'}
            body=make_body(ROUTES[2],'text',False); assert s.request(ROUTES[2],body,s.key)[0]==200 and s.calls==['1']
            s.calls.clear();s.mode='overload'; s.rejected={'1'};status,_,_=s.request(ROUTES[2],body,s.key)
            assert status>=400 and s.calls==['1']*3,(status,s.calls)
        run(('model-aware failover budget',),model_filter)


if __name__=='__main__':
    exe=Path(sys.argv[1]).resolve(strict=True); suites=sys.argv[2:] or ['wire','sync-switch','scheduler']
    passed=0; errors=[]
    def run(label, test):
        global passed
        try: test(); passed+=1
        except (AssertionError, KeyError, TypeError, ValueError, RuntimeError) as e:
            errors.append((label,str(e))); print('FAIL',label,repr(e)[:480],flush=True)
    if 'profiles' in suites or 'sync-switch' in suites:
        profile_switch_suite(exe,run)
    if 'browser' in suites:
        with fixture(exe) as s:
            set_cache(s,True,False)
            env={k:v for k,v in os.environ.items() if not k.startswith(('GH_','GITHUB_','KIRO_','CREDENTIAL_'))}
            env.update(CACHE_FIXTURE_ORIGIN=s.origin,CACHE_FIXTURE_ADMIN=s.admin_password)
            subprocess.run(['node',str(Path(__file__).with_name('test_cache_profile_ui.cjs'))],env=env,check=True,timeout=65)
            for route in ROUTES:
                run(('browser to wire',route),lambda: (check_wire(s,route,'text',None,True,zero=True),check_wire(s,route,'text',True,True),
                    check_wire(s,route,'text',False,False,zero=True,key=s.bound),check_wire(s,route,'text',True,False,key=s.bound)))
    if 'wire' in suites:
        with fixture(exe) as s: wire_suite(s,run)
    if 'sync-switch' in suites:
        global_switch_suite(exe,run)
        with fixture(exe) as s: sync_switch_suite(s,run)
        fallback_suite(exe,run)
        migration_suite(exe,run)
    if 'scheduler' in suites:
        policy_suite(exe,run)
        for load,cli in [('priority',False),('priority',True),('balanced',False),('balanced',True)]:
            with fixture(exe) as s:
                s.admin('config/load-balancing',{'mode':load},'PUT'); s.admin('config/cli-protocol',{'enabled':cli},'PUT')
                scheduler_suite(s,lambda label,test:run((load,cli,*label),test))
    print(f'{passed} passed, {len(errors)} failed',flush=True); sys.exit(bool(errors))
