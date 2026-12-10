// Run in the production machine image, with this directory and the `ws` package
// mounted read-only under /test. All credential values are generated in memory.
import assert from 'node:assert/strict';
import {contexts} from './machine_context_e2e.mjs';
import {verifyMachineFonts} from './machine_fonts_e2e.mjs';
import {spawn,spawnSync} from 'node:child_process';
import {createHash,createHmac,randomBytes,randomUUID} from 'node:crypto';
import {once} from 'node:events';
import http from 'node:http';
import https from 'node:https';
import fs from 'node:fs/promises';
import {createRequire} from 'node:module';
const {WebSocketServer}=createRequire(import.meta.url)('ws');
// Shared runners enforce sanity, not a workstation performance budget.
// Opt in explicitly on a quiet host; both modes always print measurements.
const strictBenchmark=process.env.NYXID_MACHINE_STRICT_BENCHMARK==='1';
const limits=strictBenchmark
 ? {fps:15,inputMs:100,takeoverMs:150,stopMs:1000,axWalkMs:1200}
 : {fps:8,inputMs:500,takeoverMs:2000,stopMs:5000,axWalkMs:5000};
console.log('Timing policy:',strictBenchmark?'strict benchmark':'CI sanity',JSON.stringify(limits));
const signing=randomBytes(32), nodeId=randomUUID(), auth=`nyx_nauth_${randomBytes(32).toString('hex')}`;
const token=`nyx_nreg_${randomBytes(32).toString('hex')}`;
const responses=new Map(), transfers=new Map(), output=[], frames=[], screenshotTargets=new Map(), screenshotWrites=[];
let socket, profile, child, website, browserSite;
let droppedMachineResultConnection;
let offlineUntil=0;
let conversationId=randomUUID(), turnId=randomUUID();
const values={username:`user-${randomBytes(12).toString('hex')}@example.test`,password:randomBytes(24).toString('base64url'),one_time_code:''};
const totpKey=randomBytes(20);
function totp(at=Date.now()){const counter=Buffer.alloc(8);counter.writeBigUInt64BE(BigInt(Math.floor(at/30000)));const digest=createHmac('sha1',totpKey).update(counter).digest(),offset=digest[19]&15;return String((digest.readUInt32BE(offset)&0x7fffffff)%1000000).padStart(6,'0');}
const hash=value=>createHash('sha256').update(value).digest('hex');
const siteEvents=[],results=[],gatewayCalls=[],gatewayCancels=[];
function run(command,args){const result=spawnSync(command,args,{encoding:'utf8'});assert.equal(result.status,0,`${command} failed: ${result.stderr}`);return result.stdout;}
const server=http.createServer((_req,res)=>{res.writeHead(200,{'content-type':'application/json'});res.end('{"items":[]}');});
const wss=new WebSocketServer({server});
wss.on('connection',connection=>connection.on('message',(raw,binary)=>{
  if(binary){
    if(raw.subarray(0,4).toString()==='NYXM'&&raw[4]===1&&raw.length>54&&raw.subarray(30,34).toString()==='NYXD'&&raw.readBigUInt64BE(46)===0n) {
      const id=raw.subarray(6,22).toString('hex'),target=screenshotTargets.get(id);
      if(target){screenshotTargets.delete(id);screenshotWrites.push(fs.writeFile(target,raw.subarray(54)));}
    }
    if(raw.subarray(0,4).toString()==='NYXM'&&raw[4]===10)gatewayCancels.push(raw.subarray(6,22).toString('hex'));
    if(raw.subarray(0,4).toString()==='NYXM')frames.push({at:performance.now(),bytes:raw.length,kind:raw[4],session:raw.subarray(6,22).toString('hex'),...(raw[4]===11?{payload:raw.subarray(30).toString('utf8')}:{})});
    else {const stream=transfers.get(raw.subarray(0,36).toString());if(stream){stream.chunks.push(raw.subarray(36));stream.size+=raw.length-36;assert(stream.size<=5*1024*1024);}}
    return;
  }
  const message=JSON.parse(raw);
  if(message.type==='register'){
    assert.equal(message.token,token);
    connection.send(JSON.stringify({type:'register_ok',node_id:nodeId,auth_token:auth,signing_secret:signing.toString('hex')}));
  }else if(message.type==='auth'){
    if(Date.now()<offlineUntil){connection.close();return;}
    socket=connection;
    connection.send(JSON.stringify({type:'auth_ok',heartbeat_interval_secs:10,capabilities:{proxy_binary_chunks:true}}));
  }else if(message.capabilities?.machine){profile=message.capabilities.machine;}
  else if(message.type==='proxy_response_start'){assert.equal(message.status,200);}
  else if(message.type==='proxy_response_end'){const stream=transfers.get(message.request_id);if(stream){stream.resolve(Buffer.concat(stream.chunks));transfers.delete(message.request_id);}}
  else if(message.type==='proxy_error'){transfers.get(message.request_id)?.reject(new Error('file transfer refused'));transfers.delete(message.request_id);}
  else if(message.type==='machine_service_call'&&message.operation==='job_finished'){connection.send(JSON.stringify({type:'machine_job_finished_ack',request_id:message.request_id}));}
  else if(message.type==='machine_service_call'&&message.operation==='service_call'){
    gatewayCalls.push(message.request_id);
    connection.send(JSON.stringify({type:'machine_service_response',request_id:message.request_id,status:200,headers:[['content-type','text/plain']]}));
    const packet=Buffer.alloc(35);packet.write('NYXM');packet[4]=4;Buffer.from(message.request_id.replaceAll('-',''),'hex').copy(packet,6);packet.write('start',30);connection.send(packet);
  }
  else if(message.type==='machine_result'){
   if(droppedMachineResultConnection===connection){droppedMachineResultConnection=undefined;return;}
   responses.get(message.request_id)?.(message.result);responses.delete(message.request_id);
  }
}));
server.listen(0,'127.0.0.1');await once(server,'listening');
const heartbeat=setInterval(()=>{if(socket?.readyState===1)socket.send(JSON.stringify({type:'heartbeat_ping'}));},3000);
const delay=ms=>new Promise(r=>setTimeout(r,ms));
async function waitFor(check,label,ms=45000){const end=Date.now()+ms;while(Date.now()<end){if(check())return;await delay(5);}throw new Error(`Timed out: ${label}`);}
function canonical(value){if(Array.isArray(value))return `[${value.map(canonical).join(',')}]`;if(value && typeof value==='object')return `{${Object.keys(value).sort().map(k=>JSON.stringify(k)+':'+canonical(value[k])).join(',')}}`;return JSON.stringify(value);}
function request(operation,parameters,authority,requestId){
 parameters={conversation_id:conversationId,turn_id:turnId,...parameters};
 if(operation==='exec')parameters={...parameters,runtime_id:profile.runtime_id};
 const r={type:'machine_request',request_id:requestId??randomUUID(),node_id:nodeId,operation,parameters,timestamp:Math.floor(Date.now()/1000),nonce:randomUUID()};
 const mac=createHmac('sha256',signing);
 if(authority){
  r.type='machine_request_v2';r.version=2;r.authority=authority;
  const version=Buffer.alloc(4);version.writeUInt32BE(2);
  mac.update(Buffer.from('nyxid.machine.request.v2\0')).update(createHash('sha256').update(canonical(authority)).digest()).update(version);
 }else mac.update(Buffer.from('nyxid.machine.request.v1\0'));
 const time=Buffer.alloc(8);time.writeBigInt64BE(BigInt(r.timestamp));
 for(const field of [r.request_id,nodeId,JSON.stringify(operation),createHash('sha256').update(canonical(parameters)).digest(),time,r.nonce]){
  const bytes=Buffer.isBuffer(field)?field:Buffer.from(field),length=Buffer.alloc(8);length.writeBigUInt64BE(BigInt(bytes.length));mac.update(length).update(bytes);
 }
 r.signature=mac.digest('hex');return r;
}
async function call(operation,parameters,authority,requestId,responseTimeoutMs=40000){
 const message=request(operation,parameters,authority,requestId);
 const response=new Promise((resolve,reject)=>{const timeout=setTimeout(()=>{responses.delete(message.request_id);reject(new Error(`Timed out: ${operation}`));},responseTimeoutMs);responses.set(message.request_id,result=>{clearTimeout(timeout);resolve(result);});});
 socket.send(JSON.stringify(message));const result=await response;results.push(result);return result;
}
async function callWithReconnect(operation,parameters,authority,requestId){
 const message=request(operation,parameters,authority,requestId),oldSocket=socket;
 const response=new Promise((resolve,reject)=>{const timeout=setTimeout(()=>{responses.delete(message.request_id);reject(new Error(`Timed out: ${operation} after reconnect`));},40000);responses.set(message.request_id,result=>{clearTimeout(timeout);resolve(result);});});
 droppedMachineResultConnection=oldSocket;
 oldSocket.send(JSON.stringify(message));oldSocket.terminate();
 await waitFor(()=>socket&&socket!==oldSocket&&socket.readyState===1,'machine operation reconnect',30000);
 socket.send(JSON.stringify(message));const result=await response;results.push(result);return result;
}
async function transfer(operation,path,body=Buffer.alloc(0)){
 const message=request(operation,{path,max_bytes:5*1024*1024,size:body.length,sha256:hash(body)});message.type='proxy_upload';
 const response=new Promise((resolve,reject)=>transfers.set(message.request_id,{resolve,reject,chunks:[],size:0}));
 socket.send(JSON.stringify(message));
 let sequence=0;
 for(let offset=0;offset<=body.length;offset+=65536){
  const bytes=body.subarray(offset,offset+65536),end=offset>=body.length;
  const frame=Buffer.alloc(30+bytes.length);frame.write('NYXM');frame[4]=8;frame[5]=end?1:0;
  Buffer.from(message.request_id.replaceAll('-',''),'hex').copy(frame,6);frame.writeBigUInt64BE(BigInt(sequence++),22);bytes.copy(frame,30);socket.send(frame);
  if(end)break;
  if(offset+65536>=body.length)offset=body.length-65536;
 }
 let timer;
 try{return await Promise.race([response,new Promise((_,reject)=>{timer=setTimeout(()=>reject(new Error('stream transfer timeout')),20000);})]);}
 finally{clearTimeout(timer);transfers.delete(message.request_id);}
}
async function measureFrames(label,duration,action){
 const start=performance.now();let actions=0;
 while(performance.now()-start<duration){if(action){const result=await action();assert(!result.error,JSON.stringify(result));actions++;await delay(20);}else await delay(100);}
 const end=performance.now(),sample=frames.filter(f=>f.kind===1&&f.at>=start&&f.at<=end);
 return {scenario:label,seconds:(end-start)/1000,actions,frames:sample.length,fps:sample.length*1000/(end-start),bytes_per_second:sample.reduce((sum,f)=>sum+f.bytes,0)*1000/(end-start)};
}

async function listContainerWorkers(){
 const pids=[];
 for(const entry of await fs.readdir('/proc')){
  if(!/^\d+$/.test(entry))continue;
  const pid=Number(entry);
  if(pid<=1||pid===process.pid)continue;
  const status=await fs.readFile(`/proc/${pid}/status`,'utf8').catch(()=>'');
  // Node is PID 1 in the e2e container and does not reap reparented orphans.
  if(!status||/^State:\s+Z\b/m.test(status))continue;
  const cmd=await fs.readFile(`/proc/${pid}/cmdline`).then(b=>b.toString(),()=>'');
  const uidLine=status.match(/^Uid:\s+(\d+)/m)?.[1];
  const uid=uidLine===undefined?-1:Number(uidLine);
  if([1000,1001,1002].includes(uid)||uid>=60000||/nyxid|Xvfb|openbox|dbus|at-spi|dconf|chromium|cua-driver|runuser/.test(cmd))pids.push(pid);
 }
 return pids;
}
async function killContainerWorkers(){
 for(let attempt=0;attempt<20;attempt++){
  const pids=await listContainerWorkers();
  if(pids.length===0)return;
  for(const pid of pids){try{process.kill(pid,'SIGKILL');}catch{}}
  await delay(50);
 }
 assert.deepEqual(await listContainerWorkers(),[],'all previous container workers must exit before restart');
}

try{
 run('python3',['/test/machine_native_host_e2e.py']);
 console.log('Native host: 200 first exchanges and socket-EOF exits with stdin open passed');
 await verifyMachineFonts();
 const testDirectory=await fs.mkdtemp('/tmp/nyxid-browser-test-');await fs.chmod(testDirectory,0o755);
 run('openssl',['req','-x509','-newkey','rsa:2048','-nodes','-days','1','-keyout',`${testDirectory}/tls.key`,'-out',`${testDirectory}/tls.crt`,'-subj','/CN=NyxID local test','-addext','subjectAltName=IP:127.0.0.1','-addext','basicConstraints=critical,CA:TRUE']);
 run('runuser',['-u','browser','--','mkdir','-p','/home/browser/.pki/nssdb']);
 run('runuser',['-u','browser','--','certutil','-N','-d','sql:/home/browser/.pki/nssdb','--empty-password']);
 run('runuser',['-u','browser','--','certutil','-A','-d','sql:/home/browser/.pki/nssdb','-n','NyxID local test','-t','C,,','-i',`${testDirectory}/tls.crt`]);
 website=https.createServer({key:await fs.readFile(`${testDirectory}/tls.key`),cert:await fs.readFile(`${testDirectory}/tls.crt`)},(req,res)=>{
  if(req.method==='POST'){let body='';req.on('data',chunk=>{body+=chunk;});req.on('end',()=>{const event=JSON.parse(body);if(req.url==='/signin'){const valid=event.username===values.username&&event.password===values.password&&[totp(),totp(Date.now()-30000)].includes(event.one_time_code);siteEvents.push({signed_in:valid});res.end(valid?'Signed in':'Invalid login');}else{siteEvents.push(event);res.end('ok');}});return;}
  if(req.url==='/performance'){res.setHeader('content-type','text/html');res.end('<!doctype html><title>Desktop performance</title><style>body{font:24px sans-serif;background:#fafafa}textarea{width:900px;height:140px;font:24px monospace}</style><textarea autofocus></textarea>'+Array.from({length:100},(_,i)=>`<p style="background:hsl(${i*19} 50% 85%);padding:20px">Row ${i} — desktop streaming benchmark</p>`).join(''));return;}
  res.setHeader('content-type','text/html');
  res.end(`<!doctype html><title>NyxID sign-in test</title><style>body{font:24px sans-serif;padding:30px}input{display:block;margin:20px;font:24px sans-serif}</style><form><input id="username" type="email" autofocus><input id="password" type="password"><input id="one_time_code" type="text"><button>Sign in</button></form><script>
   document.addEventListener('input',async event=>{
    const bytes=await crypto.subtle.digest('SHA-256',new TextEncoder().encode(event.target.value));
    await fetch('/result',{method:'POST',body:JSON.stringify({field:event.target.id,valueHash:Array.from(new Uint8Array(bytes),b=>b.toString(16).padStart(2,'0')).join(''),trusted:event.isTrusted})});
    if(event.target.id==='username')document.getElementById('password').focus();
    if(event.target.id==='password'){
     event.target.type='text';
     setTimeout(async()=>{await fetch('/result',{method:'POST',body:JSON.stringify({pinned:event.target.type==='password',copy_refused:!document.execCommand('copy')})});},0);
    }
   });
   document.querySelector('form').addEventListener('submit',async event=>{event.preventDefault();const result=await fetch('/signin',{method:'POST',body:JSON.stringify(Object.fromEntries(['username','password','one_time_code'].map(id=>[id,document.getElementById(id).value])))});document.body.textContent=await result.text();});
   window.addEventListener('load',()=>fetch('/result',{method:'POST',body:JSON.stringify({ready:true})}));
  </script>`);
 });
 website.listen(0,'127.0.0.1');await once(website,'listening');
 const origin=`https://127.0.0.1:${website.address().port}`;
 child=spawn('/usr/local/bin/nyxid-machine-entrypoint',['--machine','--browser','--computer'],{env:{...process.env,NYXID_MACHINE_SEPARATION:'require-separated',NYXID_NODE_TOKEN:token,NYXID_NODE_URL:`ws://127.0.0.1:${server.address().port}/api/v1/nodes/ws`},detached:true,stdio:['ignore','pipe','pipe']});
 for(const stream of [child.stdout,child.stderr])stream.on('data',bytes=>{output.push(bytes.toString());});
 await waitFor(()=>profile,'machine capabilities',60000);
 // Isolation is reported only after the first credential custody observation.
 await waitFor(()=>profile?.browser_isolated===true&&profile?.commands_isolated===true,'custody-backed isolation',60000);
 assert.equal(profile.browser_isolated,true);
 assert.equal(profile.commands_isolated,true);
 assert.equal(profile.computer_ready,true,'cua MCP must be ready');
 assert.equal(profile.saved_login_ready,true,'production signed extension and native host must connect');
 // Read-only status claims command isolation only from a fresh daemon
 // custody observation; the live separated node above proves the positive case.
 for (const separated of [true,false]) {
  const dir=`${testDirectory}/${separated?'separated':'single-user'}`;
  await fs.mkdir(dir,{mode:0o700});
  const config=`[server]\nurl = "ws://127.0.0.1:9"\n[node]\nid = "isolation-test"\nauth_token_encrypted = ""\n[machine]\nshell = true\nfiles = true\ncomputer = false\nroots = ["/workspace"]\n${separated?'agent_user = "agent"\nbrowser_user = "browser"\n':''}`;
  await fs.writeFile(`${dir}/config.toml`,config,{mode:0o600});
  if(!separated){await fs.chown(dir,1000,1000);await fs.chown(`${dir}/config.toml`,1000,1000);}
  const args=['nyxid','node','machine','--config',dir,'status'];
  const result=separated?run(args[0],args.slice(1)):run('runuser',['-u','agent','--',...args]);
  const reported=JSON.parse(result);assert.equal(reported.commands_isolated,false,'status without a fresh custody observation must not claim isolation');assert.equal(reported.credential_custody?.command,'unknown',JSON.stringify(reported.credential_custody));assert.equal(reported.computer,false);
  if(separated){
   await fs.chmod(dir,0o755);
   const exposed=JSON.parse(run(args[0],args.slice(1)));
   assert.equal(exposed.commands_isolated,false,'configured agent user is insufficient when its access probe succeeds');
  }
 }
 // Production renderers must use nested user/PID namespaces and seccomp.
 const renderers=[];
 for(const pid of await fs.readdir('/proc')) {
  if(!/^\d+$/.test(pid))continue;
  const args=await fs.readFile(`/proc/${pid}/cmdline`).then(b=>b.toString().split(/[\0\s]+/),()=>[]);
  if(!args.includes('--type=renderer'))continue;
  assert(!args.includes('--no-sandbox'));assert(!args.includes('--disable-setuid-sandbox'));
  const status=await fs.readFile(`/proc/${pid}/status`,'utf8');
  assert.match(status,/NoNewPrivs:\s+1/);assert.match(status,/Seccomp:\s+2/);
  assert(status.match(/NSpid:\s+([^\n]+)/)[1].trim().split(/\s+/).length>=2,'renderer has a nested PID namespace');
  const mapping=await fs.readFile(`/proc/${pid}/uid_map`,'utf8');
  assert.match(mapping,/\b1001\s+1\b/,'renderer namespace maps only the browser uid');
  renderers.push(pid);
 }
 assert(renderers.length>0,'a sandboxed production renderer must be running');
 const policy=JSON.parse(await fs.readFile('/etc/chromium/policies/managed/nyxid.json','utf8'));
 assert.equal(policy.DeveloperToolsAvailability,2);assert.equal(policy.RemoteDebuggingAllowed,false);
 assert.deepEqual(policy.URLBlocklist,['javascript:*','file://*']);assert.equal(policy.PasswordManagerEnabled,false);
 assert.equal(policy.ExtensionSettings[policy.ExtensionInstallForcelist[0].split(';')[0]].installation_mode,'force_installed');
 // Readiness requires the production extension's admin/non-disableable check.
 const debugProfile=`${testDirectory}/debug-refusal`;await fs.mkdir(debugProfile);await fs.chown(debugProfile,1001,1001);
 const debugProbe=spawn('runuser',['-u','browser','--','chromium','--headless=new',`--user-data-dir=${debugProfile}`,'--remote-debugging-port=0','about:blank'],{detached:true,stdio:['ignore','ignore','pipe']});
 let debugMessages='';debugProbe.stderr.on('data',bytes=>{debugMessages+=bytes.toString();});
 try{await waitFor(()=>/remote debugging.*(disallowed|disabled)|DevTools.*(disallowed|disabled)/i.test(debugMessages),'managed policy rejects DevTools',15000);assert(!debugMessages.includes('DevTools listening'));assert.equal(await fs.access(`${debugProfile}/DevToolsActivePort`).then(()=>true,()=>false),false);}
 finally{try{process.kill(-debugProbe.pid,'SIGTERM');}catch{}}
 const boundary=await call('exec',{job_id:randomUUID(),conversation_id:randomUUID(),command:`python3 - <<'CHECK'
import os,socket,ctypes,errno,platform,subprocess
assert 'NoNewPrivs:\t1' in open('/proc/self/status').read()
assert 'DBUS_SESSION_BUS_ADDRESS' not in os.environ and 'AT_SPI_BUS_ADDRESS' not in os.environ
libc=ctypes.CDLL(None,use_errno=True)
unshare,setns,clone=(97,268,220) if platform.machine()=='aarch64' else (272,308,56)
for number,arg,expected in [(unshare,0,errno.EPERM),(setns,-1,errno.EPERM),(435,0,errno.ENOSYS)]+[(clone,flag,errno.EPERM) for flag in [0x80,0x20000,0x2000000,0x4000000,0x8000000,0x10000000,0x20000000,0x40000000]]:
 assert libc.syscall(number,arg,0,0,0,0)==-1
 assert ctypes.get_errno()==expected,(number,ctypes.get_errno())
assert subprocess.run(['unshare','-Ur','true'],capture_output=True).returncode!=0
subprocess.run(['git','init','-q','/workspace/namespace-filter-git'],check=True)
subprocess.run(['git','-C','/workspace/namespace-filter-git','-c','user.name=Test','-c','user.email=test@example.test','commit','--allow-empty','-qm','works'],check=True)
for path in ['/etc/chromium/policies/managed/nyxid.json','/opt/nyxid/machine-browser/filler.crx','/etc/chromium/native-messaging-hosts/dev.nyxid.machine_filler.json']:
 assert not os.access(path,os.W_OK)
assert not os.access('/var/lib/nyxid-machine/desktop/browser-profile',os.R_OK)
assert not os.access('/var/lib/nyxid-machine-update',os.W_OK)
s=socket.socket(socket.AF_UNIX)
try: s.connect('/var/lib/nyxid-machine/desktop/browser-run/filler.sock')
except PermissionError: pass
else: raise AssertionError('agent reached supervisor socket')
CHECK`,cwd:'/workspace',services:[],timeout_secs:10});
 assert.equal(boundary.exit_code,0,JSON.stringify(boundary));
 const result=await call('exec',{job_id:randomUUID(),conversation_id:randomUUID(),command:'id -u; git --version',cwd:'/workspace',services:[],timeout_secs:10});
 assert.equal(result.exit_code,0,JSON.stringify(result));assert.match(result.stdout,/1000/);
 const transferBytes=randomBytes(2*1024*1024),transferStarted=performance.now();
 const written=JSON.parse((await transfer('save_attachment','/workspace/transfer.bin',transferBytes)).toString());
 assert.equal(written.sha256,hash(transferBytes));
 assert.equal(hash(await transfer('share_file','/workspace/transfer.bin')),hash(transferBytes));
 const transferMs=performance.now()-transferStarted;

 const desktop=await call('computer',{tool:'get_desktop_state',arguments:{max_image_dimension:1280}});
 assert.equal(desktop.isError,undefined,JSON.stringify(desktop).slice(0,300));
 assert(desktop.content?.some(item=>item.type==='image'),'cua must capture the real Xvfb desktop');
 const computer=(tool,arguments_)=>call('computer',{tool,arguments:tool.startsWith('clipboard_')?arguments_:{...arguments_,target:{kind:'desktop',display_id:'primary'}}});
 await computer('hotkey',{keys:['CTRL','L']});await computer('type_text',{text:origin});await computer('press_key',{key:'ENTER'});
 await waitFor(()=>siteEvents.some(e=>e.ready),'trusted local sign-in page');
 const mismatch=await call('fill_login',{field:'username',allowed_origins:['https://wrong.example.test'],value:values.username});
 assert.equal(mismatch.status,'refused');assert(!siteEvents.some(e=>e.field));
 const wrongField=await call('fill_login',{field:'password',allowed_origins:[origin],value:values.password});
 assert.equal(wrongField.status,'refused');assert(!siteEvents.some(e=>e.field));
 // Generate the code immediately before insertion. Like a real TOTP verifier,
 // the fixture accepts the preceding 30-second step if submission crosses it.
 for(const field of Object.keys(values)){
  if(field==='one_time_code')values[field]=totp();
  const value=values[field];
  if(field==='password')assert.notEqual((await computer('clipboard_write',{text:'nyxid-copy-sentinel'})).isError,true);
  const filled=await call('fill_login',{field,allowed_origins:[origin],value});
  assert.equal(filled.status,'filled',JSON.stringify(filled));
  await waitFor(()=>siteEvents.some(e=>e.field===field),'trusted input event');
  const event=siteEvents.find(e=>e.field===field);assert.equal(event.valueHash,hash(value));assert.equal(event.trusted,true);
  if(field==='password'){
   await waitFor(()=>siteEvents.some(e=>e.pinned),'password reveal pinning');
   await computer('hotkey',{keys:['CTRL','A']});await computer('hotkey',{keys:['CTRL','C']});
   const clipboard=await computer('clipboard_read',{include_text:true});assert(JSON.stringify(clipboard).includes('nyxid-copy-sentinel'),'a real copy gesture cannot replace the clipboard with the password');
   await computer('press_key',{key:'TAB'});
  }
 }
 assert(siteEvents.some(e=>e.pinned && e.copy_refused),'reveal and copy must be blocked');
 await computer('press_key',{key:'ENTER'});await waitFor(()=>siteEvents.some(e=>e.signed_in),'complete username/password/TOTP sign-in');
 await computer('hotkey',{keys:['CTRL','L']});await computer('type_text',{text:"javascript:fetch('/result',{method:'POST',body:JSON.stringify({javascript_executed:true})})"});await computer('press_key',{key:'ENTER'});await delay(500);
 assert(!siteEvents.some(e=>e.javascript_executed),'managed policy blocks javascript URLs');
 const privateClipboard=await computer('clipboard_write',{file_path:'/var/lib/nyxid-machine/desktop/browser-profile/Preferences'});
 assert(privateClipboard.error||privateClipboard.isError,'clipboard cannot read the browser profile');
 const encoded=Object.values(values).flatMap(value=>[value,Buffer.from(value).toString('base64'),Buffer.from(value).toString('base64url'),Buffer.from(value).toString('hex'),encodeURIComponent(value)]);
 const scrubbed=await call('exec',{job_id:randomUUID(),conversation_id:randomUUID(),command:`printf '%s' '${encoded.join('|')}'`,cwd:'/workspace',services:[],timeout_secs:10});
 assert.equal(scrubbed.exit_code,0);assert(scrubbed.stdout.includes('[redacted]'));
 for(const value of Object.values(values)){assert(!JSON.stringify(results).includes(value),'tool results never disclose saved-login values');assert(!output.join('').includes(value),'node logs never disclose saved-login values');}

 // A small realistic task: filter a catalog, choose a result, complete a form,
 // choose priority and submit. Each extension action also observes the page.
 const savedTasks=[],ticketPosts=[],priorityPosts=[],pastePosts=[];
 browserSite=http.createServer((req,res)=>{
  if(req.method==='POST'&&req.url==='/owner-paste'){const chunks=[];req.on('data',chunk=>{chunks.push(chunk);});req.on('end',()=>{const body=JSON.parse(Buffer.concat(chunks).toString('utf8'));pastePosts.push(body.value);res.setHeader('content-type','text/plain');res.end('ok');});return;}
  if(req.url==='/owner-paste'){
   res.setHeader('content-type','text/html');
   res.end(`<!doctype html><title>Owner paste fixture</title>
   <style>body{margin:0;padding:30px;font:20px sans-serif}#log{display:block;width:720px;height:240px;margin-bottom:24px;font:16px monospace}#submit{width:200px;height:56px;font:20px sans-serif}</style>
   <textarea id="log"></textarea><button id="submit" type="button">Submit handover</button>
   <script>
    const area=document.querySelector('#log'),submit=document.querySelector('#submit');
    area.addEventListener('focus',()=>fetch('/event?paste=focused'));
    area.addEventListener('mouseup',()=>fetch('/event?paste=clicked'));
    submit.addEventListener('click',()=>fetch('/owner-paste',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({value:area.value})}));
    function emitReady(){
     if(outerWidth<innerWidth||outerHeight<innerHeight||outerWidth<=0||outerHeight<=0){
      setTimeout(emitReady,10);
      return;
     }
     const uiX=(outerWidth-innerWidth)/2,uiY=outerHeight-innerHeight-uiX;
     const box=area.getBoundingClientRect(),btn=submit.getBoundingClientRect();
     fetch('/event?'+new URLSearchParams({
      paste:'ready',
      x:Math.round(screenX+uiX+box.left+box.width/2),
      y:Math.round(screenY+uiY+box.top+box.height/2),
      submit_x:Math.round(screenX+uiX+btn.left+btn.width/2),
      submit_y:Math.round(screenY+uiY+btn.top+btn.height/2),
      blur_x:Math.round(screenX+uiX+box.right+80),
      blur_y:Math.round(screenY+uiY+box.top+40)
     }));
    }
    window.addEventListener('load',emitReady);
   </script>`);
   return;
  }
  if(req.method==='POST'&&req.url==='/ticket-form'){let body='';req.on('data',chunk=>{body+=chunk;});req.on('end',()=>{ticketPosts.push(body);res.setHeader('content-type','text/html');res.end('<!doctype html><title>Ticket recorded</title><h1>Ticket recorded</h1>');});return;}
  if(req.url==='/ticket-form'){res.setHeader('content-type','text/html');res.end('<!doctype html><title>Ticket form</title><form method="post" action="/ticket-form"><input name="note" aria-label="Ticket note" value="draft"><button type="submit">Record ticket</button></form>');return;}
  if(req.method==='POST'&&(req.url==='/priority-form'||req.url==='/priority-form-enabled')){let body='';req.on('data',chunk=>{body+=chunk;});req.on('end',()=>{priorityPosts.push({url:req.url,body});res.setHeader('content-type','text/html');res.end('<!doctype html><title>Priority recorded</title><h1>Priority recorded</h1>');});return;}
  if(req.url==='/priority-form'||req.url==='/priority-form-enabled'){const retired=req.url==='/priority-form'?'<option disabled>Retired</option>':'<option>Retired</option>';res.setHeader('content-type','text/html');res.end(`<!doctype html><title>Priority form</title><form method="post" action="${req.url}"><label>Priority<select id="priority" name="priority"><option>Normal</option>${retired}<option>High</option><option>Urgent</option></select></label><button type="submit">Save priority</button></form><script>const s=document.querySelector('#priority');for(const k of ['input','change'])s.addEventListener(k,e=>fetch('/event?select_kind='+k+'&select_value='+encodeURIComponent(s.value)+'&select_trusted='+e.isTrusted));</script>`);return;}
  if(req.url==='/queue'){res.setHeader('content-type','text/html');res.end('<!doctype html><title>Shift queue</title><h1>Shift queue</h1><a href="/ticket">Open ticket 100</a><script>document.title="Shift queue ("+history.length+")";</script>');return;}
  if(req.url==='/ticket'){res.setHeader('content-type','text/html');res.end('<!doctype html><title>Ticket 100</title><h1>Ticket 100</h1><script>document.title="Ticket 100 ("+history.length+")";</script>');return;}
  if(req.url.startsWith('/kanban')){
   const requested=new URL(req.url,'http://fixture').searchParams.get('round');
   const round=requested==='2'?'2':'1';
   res.setHeader('content-type','text/html');
   res.end(`<!doctype html><title>Kanban fixture</title>
   <style>body{margin:0;padding:30px;font:20px sans-serif;display:flex;gap:40px}section{width:320px;height:360px;border:2px solid #333;padding:20px;box-sizing:border-box}#card{width:240px;height:80px;background:#4a90e2;color:#fff;padding:16px}</style>
   <section id="pending"><h2>Pending</h2><p id="card" draggable="true">Ticket 44</p></section>
   <section id="assigned"><h2>Assigned</h2></section>
   <script>
    const round=${JSON.stringify(round)};
    const send=data=>fetch('/event?'+new URLSearchParams({round,...data}));
    const card=document.querySelector('#card'),assigned=document.querySelector('#assigned'),pending=document.querySelector('#pending');
    card.addEventListener('pointerdown',e=>send({kanban:'pointerdown',x:Math.round(e.clientX),y:Math.round(e.clientY)}));
    card.addEventListener('dragstart',e=>{e.dataTransfer.setData('text/plain',card.id);send({kanban:'dragstart',x:Math.round(e.clientX),y:Math.round(e.clientY)});});
    card.addEventListener('dragend',e=>send({kanban:'dragend',x:Math.round(e.clientX),y:Math.round(e.clientY),parent:card.parentElement.id,pending:pending.querySelectorAll('#card').length,assigned:assigned.querySelectorAll('#card').length,title:document.title}));
    assigned.addEventListener('dragenter',e=>send({kanban:'dragenter',x:Math.round(e.clientX),y:Math.round(e.clientY)}));
    assigned.addEventListener('dragover',e=>e.preventDefault());
    assigned.addEventListener('drop',e=>{
     e.preventDefault();
     const id=e.dataTransfer.getData('text/plain');
     if(id)assigned.append(document.getElementById(id));
     document.title='Ticket 44 assigned';
     send({kanban:'drop',x:Math.round(e.clientX),y:Math.round(e.clientY),parent:card.parentElement.id});
    });
    function emitReady(){
     if(outerWidth<innerWidth||outerHeight<innerHeight||outerWidth<=0||outerHeight<=0){
      setTimeout(emitReady,10);
      return;
     }
     const uiX=(outerWidth-innerWidth)/2,uiY=outerHeight-innerHeight-uiX;
     const cardRect=card.getBoundingClientRect(),assignedRect=assigned.getBoundingClientRect();
     send({
      kanban:'ready',
      from_x:Math.round(screenX+uiX+cardRect.left+cardRect.width/2),
      from_y:Math.round(screenY+uiY+cardRect.top+cardRect.height/2),
      to_x:Math.round(screenX+uiX+assignedRect.left+assignedRect.width/2),
      edge_x:Math.round(screenX+uiX+assignedRect.left+8),
      to_y:Math.round(screenY+uiY+assignedRect.top+assignedRect.height/2)
     });
    }
    window.addEventListener('load',emitReady);
   </script>`);
   return;
  }
  if(req.url.startsWith('/owner-input')){
   res.setHeader('content-type','text/html');
   res.end(`<!doctype html><title>Owner input fixture</title>
   <style>body{margin:0;padding:40px;font:20px sans-serif}button{font:24px sans-serif;padding:24px 48px}</style>
   <button id="counter">Count clicks</button>
   <script>
    const send=data=>fetch('/event?'+new URLSearchParams(data));
    const btn=document.querySelector('#counter');
    btn.addEventListener('click',e=>send({owner_input:'click',detail:e.detail}));
    btn.addEventListener('dblclick',e=>send({owner_input:'dblclick',detail:e.detail}));
    window.addEventListener('keydown',e=>send({owner_input:'keydown',key:e.key}));
    function emitReady(){
     if(outerWidth<innerWidth||outerHeight<innerHeight||outerWidth<=0||outerHeight<=0){setTimeout(emitReady,10);return;}
     const uiX=(outerWidth-innerWidth)/2,uiY=outerHeight-innerHeight-uiX;
     const r=btn.getBoundingClientRect();
     send({owner_input:'ready',btn_x:Math.round(screenX+uiX+r.left+r.width/2),btn_y:Math.round(screenY+uiY+r.top+r.height/2),body_x:Math.round(screenX+uiX+400),body_y:Math.round(screenY+uiY+260)});
    }
    window.addEventListener('load',emitReady);
   </script>`);
   return;
  }
  if(req.url.startsWith('/owner-ticket')){
   const requested=new URL(req.url,'http://fixture').searchParams.get('trial')??'';
   const trial=/^[0-9]{1,3}$/.test(requested)?requested:'0';
   res.setHeader('content-type','text/html');
   res.end(`<!doctype html><title>Owner ticket ${trial}</title>
   <script>
    window.addEventListener('keydown',e=>fetch('/event?'+new URLSearchParams({owner_input:'ticket_keydown',trial:${JSON.stringify(trial)},key:e.key})));
    window.addEventListener('load',()=>fetch('/event?'+new URLSearchParams({owner_input:'ticket_load',trial:${JSON.stringify(trial)}})));
   </script><h1>Ticket ${trial}</h1>`);
   return;
  }
  if(req.url.startsWith('/event?')) {siteEvents.push(Object.fromEntries(new URL(req.url,'http://fixture').searchParams));res.end('ok');return;}
  if(req.url==='/trusted') {res.setHeader('content-type','text/html');res.end(`<!doctype html><title>Trusted interactions</title><style>body{padding:30px;font:20px sans-serif}button,a,input{display:block;margin:20px}</style>
   <button onclick="if(event.isTrusted && navigator.userActivation.isActive){window.open('/popup');fetch('/event?popup=trusted')}">Open popup</button>
   <a target="_blank" href="/blank">New tab link</a><input type="file" aria-label="Choose file" onclick="fetch('/event?file='+event.isTrusted+'&activation='+navigator.userActivation.isActive)">
   <button id="covered" onclick="fetch('/event?covered=clicked')">Covered target</button><script>const b=document.querySelector('#covered'),r=b.getBoundingClientRect();const o=document.createElement('div');Object.assign(o.style,{position:'fixed',left:r.left+'px',top:r.top+'px',width:r.width+'px',height:r.height+'px',background:'pink',zIndex:9999});document.body.append(o)</script>`);return;}
  if(req.url==='/frames') {res.setHeader('content-type','text/html');res.end(`<!doctype html><title>Frame fixture</title><h1>Embedded form</h1><iframe title="Cross-origin form" src="http://localhost:${browserSite.address().port}/frame-form" width="900" height="450"></iframe>`);return;}
  if(req.url==='/frame-form') {res.setHeader('content-type','text/html');res.end(`<!doctype html><h2>Child form</h2><form onsubmit="event.preventDefault();fetch('/event?frame='+encodeURIComponent(document.querySelector('#entry').value));document.querySelector('h2').textContent='Child saved'"><label>Embedded name<input id="entry"></label><input type="password" aria-label="Embedded password" value="iframe-private-value"><button>Submit embedded</button></form>`);return;}
  if(req.url==='/large') {res.setHeader('content-type','text/html');res.end('<!doctype html><title>Large fixture</title>'+Array.from({length:500},(_,i)=>`<section><button aria-label="Row ${String(i).padStart(3,'0')}" role="group"><input aria-label="Child ${i}"></button></section>`).join(''));return;}
  if(['/popup','/blank'].includes(req.url)) {res.setHeader('content-type','text/html');res.end('<!doctype html><title>Opened trusted</title><h1>Opened</h1>');return;}
  if(req.url.startsWith('/saved?')){savedTasks.push(Object.fromEntries(new URL(req.url,'http://fixture').searchParams));res.end('saved');return;}
  if(req.url==='/storage'){res.setHeader('content-type','text/html');res.end(`<!doctype html><title>Storage test</title><p id="q"></p><button onclick="localStorage.setItem('shift','night');render()">Switch to night</button><script>function render(){document.querySelector('#q').textContent='Queue '+(localStorage.getItem('shift')||'day');}render();</script>`);return;}
  res.setHeader('content-type','text/html');res.end(`<!doctype html><title>Machine browser fixture</title>
  <style>body{font:20px sans-serif;padding:30px}input,button,select{display:block;margin:16px}</style>
  <h1>Project catalog</h1><label>Search projects<input id="search" type="search" oninput="document.querySelector('#choose').hidden=!('atlas'.includes(this.value.toLowerCase()))"></label>
  <button id="choose" onclick="document.querySelector('#details').hidden=false">Choose Atlas</button>
  <form id="details" hidden onsubmit="event.preventDefault();document.querySelector('h1').textContent='Task saved';console.log('fixture saved');fetch('/saved?'+new URLSearchParams(new FormData(this)))">
  <label>Task title<input id="task" name="title"></label><label>Priority<select id="priority" name="priority"><option>Normal</option><option>High</option></select></label><button>Save task</button></form>
  <input type="password" aria-label="Protected password" value="fixture-password"><input autocomplete="one-time-code" aria-label="Protected code" value="123456">
  <script>console.log('fixture loaded');fetch('/loaded')</script>`);
 });
 browserSite.listen(0,'127.0.0.1');await once(browserSite,'listening');
 const browserUrl=`http://127.0.0.1:${browserSite.address().port}/`;
 const browser=async(action,args={},which='secure')=>{
  const result=await call('browser',{browser:which,action,...args});
  if(which==='dev'&&result.error)console.error('Developer browser error:',JSON.stringify(result.error));
  return result;
 };
 // Persisted-profile recovery: do not use a new user-data-dir for any case.
 const secureProfile='/var/lib/nyxid-machine/desktop/browser-profile';
 const secureSocket='/var/lib/nyxid-machine/desktop/browser-run/filler.sock';
 const extensionId=policy.ExtensionInstallForcelist[0].split(';')[0];
 async function securePids(){
  const pids=[];
  for(const pid of await fs.readdir('/proc')){
   if(!/^\d+$/.test(pid))continue;
   const args=await fs.readFile(`/proc/${pid}/cmdline`).then(b=>b.toString().split('\0'),()=>[]);
   if(args.includes(`--user-data-dir=${secureProfile}`)&&!args.some(a=>a.startsWith('--type=')))pids.push(Number(pid));
  }
  return pids;
 }
 async function healthySecure(label){
  const before=siteEvents.length;
  const state=await browser('navigate',{url:origin});
  assert.equal(state.status,'ok',`${label}: ${JSON.stringify(state)}`);
  await waitFor(()=>siteEvents.slice(before).some(e=>e.ready),`${label} page ready`);
  for(const field of ['username','password']){
   const start=siteEvents.length;
   const filled=await call('fill_login',{field,allowed_origins:[origin],value:values[field]});
   assert.equal(filled.status,'filled',`${label} fill ${field}: ${JSON.stringify(filled)}`);
   await waitFor(()=>siteEvents.slice(start).some(e=>e.field===field&&e.valueHash===hash(values[field])),`${label} trusted fill`);
  }
  console.log(`Secure persisted profile: ${label} browser action + fill_login passed`);
 }
 const socketBefore=await fs.stat(secureSocket),pidsBefore=await securePids();
 const statusReport=JSON.parse(run('nyxid',['node','machine','--config','/var/lib/nyxid-machine/node','status']));
 assert.equal(statusReport.saved_login_ready,true);
 assert.equal((await fs.stat(secureSocket)).ino,socketBefore.ino,'status cannot replace the supervisor socket');
 assert.deepEqual(await securePids(),pidsBefore,'status cannot launch another Chromium');
 await healthySecure('read-only machine status');
 // Repeated idle native-host disconnects must preserve Chromium and its tabs.
 async function nativePids(){
  const pids=[];
  for(const pid of await fs.readdir('/proc')){
   if(!/^\d+$/.test(pid))continue;
   const args=await fs.readFile(`/proc/${pid}/cmdline`).then(b=>b.toString().split('\0'),()=>[]);
   if(args.includes('machine-native-host'))pids.push(Number(pid));
  }
  return pids;
 }
 for(let cycle=0;cycle<5;cycle++){
  const killed=await nativePids();
  assert(killed.length>0,'connected native host exists');
  for(const pid of killed)process.kill(pid,'SIGKILL');
  // Let the extension reconnect without any request resetting its backoff.
  const deadline=Date.now()+10000;
  while(!(await nativePids()).some(pid=>!killed.includes(pid))){
   assert(Date.now()<deadline,'native host reconnects before supervisor repair');
   await delay(50);
  }
  await delay(250); // allow hello to reach the supervisor before the next kill
  assert.deepEqual(await securePids(),pidsBefore,'native reconnect must not relaunch Chromium');
 }
 const reconnected=await browser('snapshot');
 assert.equal(reconnected.status,'ok',JSON.stringify(reconnected));
 assert.deepEqual(await securePids(),pidsBefore,'first request after reconnect preserves Chromium');
 console.log('Repeated native reconnects preserve the secure Chromium PID: passed');
 for(const scenario of ['plain relaunch','package hash change','missing package']){
  // Freeze only the daemon while arranging the crash; no profile writes race Chromium.
  process.kill(child.pid,'SIGSTOP');
  try{
   for(const pid of await securePids())process.kill(pid,'SIGKILL');
   await delay(150);
   if(scenario==='package hash change')await fs.writeFile('/var/lib/nyxid-machine/desktop/browser-run/extension-package-sha256','old-package');
   if(scenario==='missing package')await fs.rm(`${secureProfile}/Default/Extensions/${extensionId}`,{recursive:true,force:true});
  } finally {process.kill(child.pid,'SIGCONT');}
  await healthySecure(scenario);
 }
 // Fresh secure browser (#3378, #3381): kill Chromium so the next navigate starts
 // on a brand-new window with omnibox focus, then verify trusted type stays in
 // the page and two-navigate back/forward restore history without browser_unavailable.
 process.kill(child.pid,'SIGSTOP');
 try{for(const pid of await securePids())process.kill(pid,'SIGKILL');await delay(150);}
 finally{process.kill(child.pid,'SIGCONT');}
 const formPage=await browser('navigate',{url:browserUrl+'ticket-form'});
 assert.equal(formPage.status,'ok',JSON.stringify(formPage));
 const noteInput=formPage.snapshot.elements.find(e=>e.label==='Ticket note');
 assert(noteInput,'ticket note input visible');
 const typedNote=await browser('type',{ref:noteInput.ref,text:'approved 42'});
 assert.equal(typedNote.status,'ok',JSON.stringify(typedNote));
 assert.equal(typedNote.input_mode,'trusted');
 assert.equal(typedNote.snapshot.url,browserUrl+'ticket-form','type must keep tab on form origin');
 const beforeSubmit=await browser('snapshot');
 assert.equal(beforeSubmit.snapshot.url,browserUrl+'ticket-form');
 const recordButton=beforeSubmit.snapshot.elements.find(e=>e.label==='Record ticket');
 assert(recordButton,'record ticket button visible');
 const submittedTicket=await browser('click',{ref:recordButton.ref});
 assert.equal(submittedTicket.status,'ok',JSON.stringify(submittedTicket));
 await waitFor(()=>ticketPosts.length===1,'ticket form POST received',10000);
 assert.equal(ticketPosts.length,1,'single click submits exactly one POST');
 assert.equal(new URLSearchParams(ticketPosts[0]).get('note'),'approved 42');
 assert.equal(submittedTicket.snapshot.url,browserUrl+'ticket-form');
 // Native select with a disabled option before target (#3387): refuse disabled target,
 // select High skipping Retired, fire trusted input/change, and submit High once.
 for(const [path,checkDisabled] of [['priority-form',true],['priority-form-enabled',false]]){
  const priorPosts=priorityPosts.length,priorEvents=siteEvents.length;
  const prioPage=await browser('navigate',{url:browserUrl+path});
  assert.equal(prioPage.status,'ok',JSON.stringify(prioPage));
  const prioSelect=prioPage.snapshot.elements.find(e=>e.label==='Priority');
  assert(prioSelect,'priority select visible');
  if(checkDisabled){
   const disabledChoice=await browser('select',{ref:prioSelect.ref,value:'Retired'});
   assert.equal(disabledChoice.status,'refused',JSON.stringify(disabledChoice));
   assert.match(disabledChoice.reason,/^invalid_option/);
   assert(!siteEvents.slice(priorEvents).some(e=>e.select_kind),'refused disabled option must not fire input/change');
  }
  const chosen=await browser('select',{ref:prioSelect.ref,value:'High'});
  assert.equal(chosen.status,'ok',JSON.stringify(chosen));
  assert.equal(chosen.input_mode,'trusted');
  await waitFor(()=>siteEvents.slice(priorEvents).some(e=>e.select_kind==='input'&&e.select_value==='High'&&e.select_trusted==='true')&&siteEvents.slice(priorEvents).some(e=>e.select_kind==='change'&&e.select_value==='High'&&e.select_trusted==='true'),`${path} trusted input and change`,10000);
  const saveBtn=chosen.snapshot.elements.find(e=>e.label==='Save priority');
  assert(saveBtn,'save priority button visible');
  const submittedPrio=await browser('click',{ref:saveBtn.ref});
  assert.equal(submittedPrio.status,'ok',JSON.stringify(submittedPrio));
  await waitFor(()=>priorityPosts.length===priorPosts+1,`${path} POST received`,10000);
  assert.equal(priorityPosts.length,priorPosts+1,'single click submits exactly one POST');
  assert.equal(new URLSearchParams(priorityPosts[priorPosts].body).get('priority'),'High');
 }
 // Direct navigate history (#3381): two navigates in one tab restore via back/forward.
 const queueNav=await browser('navigate',{url:browserUrl+'queue'});
 assert.equal(queueNav.status,'ok',JSON.stringify(queueNav));
 const historyTab=queueNav.snapshot.tab_id;
 const ticketNav=await browser('navigate',{tab_id:historyTab,url:browserUrl+'ticket'});
 assert.equal(ticketNav.status,'ok',JSON.stringify(ticketNav));
 assert.equal(ticketNav.snapshot.tab_id,historyTab);
 assert.match(ticketNav.snapshot.title,/Ticket 100/);
 const navBack=await browser('back',{tab_id:historyTab});
 assert.equal(navBack.status,'ok',JSON.stringify(navBack));
 assert.equal(navBack.snapshot.url,browserUrl+'queue');
 assert.match(navBack.snapshot.title,/Shift queue/);
 const afterBackSnap=await browser('snapshot',{tab_id:historyTab});
 assert.equal(afterBackSnap.snapshot.url,browserUrl+'queue');
 const navForward=await browser('forward',{tab_id:historyTab});
 assert.equal(navForward.status,'ok',JSON.stringify(navForward));
 assert.equal(navForward.snapshot.url,browserUrl+'ticket');
 assert.match(navForward.snapshot.title,/Ticket 100/);
 // Clean single-entry tab refuses back with no_back_history (never browser_unavailable),
 // and ordinary link navigation still supports back and forward.
 const cleanTab=await browser('tabs_new',{url:browserUrl+'queue'});
 assert.equal(cleanTab.status,'ok',JSON.stringify(cleanTab));
 const cleanTabId=cleanTab.snapshot.tab_id;
 const noBackResult=await browser('back',{tab_id:cleanTabId});
 assert.equal(noBackResult.status,'refused',JSON.stringify(noBackResult));
 assert.match(noBackResult.reason,/^no_back_history/);
 assert.notEqual(noBackResult.reason,'browser_unavailable');
 assert.equal(noBackResult.snapshot.url,browserUrl+'queue');
 const ticketLink=cleanTab.snapshot.elements.find(e=>e.label==='Open ticket 100');
 assert(ticketLink,'queue link visible');
 const viaLink=await browser('click',{tab_id:cleanTabId,ref:ticketLink.ref});
 assert.equal(viaLink.status,'ok',JSON.stringify(viaLink));
 assert.equal(viaLink.snapshot.url,browserUrl+'ticket');
 const linkBack=await browser('back',{tab_id:cleanTabId});
 assert.equal(linkBack.status,'ok',JSON.stringify(linkBack));
 assert.equal(linkBack.snapshot.url,browserUrl+'queue');
 assert.match(linkBack.snapshot.title,/Shift queue/);
 const linkForward=await browser('forward',{tab_id:cleanTabId});
 assert.equal(linkForward.status,'ok',JSON.stringify(linkForward));
 assert.equal(linkForward.snapshot.url,browserUrl+'ticket');
 assert.match(linkForward.snapshot.title,/Ticket 100/);
 await browser('tabs_close',{tab_id:cleanTabId});
 console.log('Fresh secure browser trusted form type/POST and direct/link history back/forward: passed');
 let observed=await browser('navigate',{url:browserUrl});
 assert.equal(observed.status,'ok',JSON.stringify(observed));
 assert.match(observed.snapshot.text,/Project catalog/);
 assert(!JSON.stringify(observed).includes('fixture-password'));assert(!JSON.stringify(observed).includes('123456'));
 const protectedField=observed.snapshot.elements.find(e=>e.label==='Protected password');
 assert.equal((await browser('type',{ref:protectedField.ref,text:'refused'})).status,'refused');
 // Navigation's DOM result can precede the AT-SPI title/tree update. Wait for
 // this fixture's window and content, never fall back to an unrelated window.
 let win,state;
 const axDeadline=performance.now()+15000;
 do {
  const windows=(await call('computer',{tool:'list_windows',arguments:{}})).structuredContent?.windows??[];
  win=windows.find(w=>JSON.stringify(w).includes('Machine browser fixture'));
  if(win)state=await call('computer',{tool:'get_window_state',arguments:{pid:win.pid,window_id:win.window_id,include_screenshot:false,timeout_ms:limits.axWalkMs}});
  if(state && JSON.stringify(state).includes('Project catalog'))break;
  await delay(100);
 }while(performance.now()<axDeadline);
 assert(state && !state.structuredContent?.degraded_reason,JSON.stringify(state)?.slice(0,1800));
 assert(JSON.stringify(state).includes('Project catalog'),'AX must include visible page text');
 const indexed=state.structuredContent.elements.find(e=>e.label?.includes('Choose Atlas'));
 assert(indexed?.element_token,'AX must expose an indexed interactive element');
 const clicked=await call('computer',{tool:'click',arguments:{element_token:indexed.element_token,target:{kind:'window',pid:win.pid,window_id:win.window_id},delivery_mode:'foreground'}});
 assert(!clicked.error && !clicked.isError,JSON.stringify(clicked));
 assert((await browser('snapshot')).snapshot.elements.some(e=>e.label==='Task title'),'element-indexed cua click reveals the form');
 // The same task over the general computer path: each action must be followed
 // by a separate AX observation. This is measured with AX fixed on this image,
 // so the comparison does not exaggerate the old image's blind-browser cost.
 let cuaCalls=0,cuaState;
 const cuaTaskStart=performance.now();
 async function cuaStep(tool,args={}){
  cuaCalls++;
  const result=tool==='get_window_state'
   ?await call('computer',{tool,arguments:{pid:win.pid,window_id:win.window_id,include_screenshot:false,timeout_ms:limits.axWalkMs}})
   :await computer(tool,args);
  assert(!result.error&&!result.isError,JSON.stringify(result));return result;
 }
 async function observe(){cuaState=await cuaStep('get_window_state');}
 async function clickLabel(label){
  let element=cuaState.structuredContent.elements.find(e=>e.label===label);
  const deadline=performance.now()+15000;
  while(!element?.element_token && performance.now()<deadline){
   await delay(100);await observe();
   element=cuaState.structuredContent.elements.find(e=>e.label===label);
  }
  assert(element?.element_token,`AX missing ${label}: ${JSON.stringify(cuaState)}`);
  cuaCalls++;
  const result=await call('computer',{tool:'click',arguments:{element_token:element.element_token,target:{kind:'window',pid:win.pid,window_id:win.window_id},delivery_mode:'foreground'}});
  assert(!result.error&&!result.isError,JSON.stringify(result));
 }
 await cuaStep('hotkey',{keys:['CTRL','L']});await cuaStep('type_text',{text:browserUrl});await cuaStep('press_key',{key:'ENTER'});await observe();
 await clickLabel('Search projects');await cuaStep('type_text',{text:'Atlas'});await observe();
 await clickLabel('Choose Atlas');await observe();
 await clickLabel('Task title');await cuaStep('type_text',{text:'Review machine integration'});await observe();
 await clickLabel('Priority');await cuaStep('press_key',{key:'END'});await cuaStep('press_key',{key:'ENTER'});await observe();
 await clickLabel('Save task');await observe();
 assert(JSON.stringify(cuaState).includes('Task saved'));
 await waitFor(()=>savedTasks.length===1,'cua task saved');
 assert.deepEqual(savedTasks[0],{title:'Review machine integration',priority:'High'});
 console.log('Cua browser task:',JSON.stringify({calls:cuaCalls,wall_ms:performance.now()-cuaTaskStart}));
 const taskStart=performance.now();let taskCalls=0;
 async function step(action,args={}){taskCalls++;observed=await browser(action,args);assert.equal(observed.status,'ok',JSON.stringify(observed));return observed;}
 const ref=label=>{const e=observed.snapshot.elements.find(e=>e.label===label);assert(e,`missing ${label}`);return e.ref;};
 await step('navigate',{url:browserUrl});
 await step('type',{ref:ref('Search projects'),text:'Atlas'});
 await step('click',{ref:ref('Choose Atlas')});
 await step('type',{ref:ref('Task title'),text:'Review machine integration'});
 await step('select',{ref:ref('Priority'),value:'High'});
 await step('click',{ref:ref('Save task')});
 assert.match(observed.snapshot.text,/Task saved/);
 await waitFor(()=>savedTasks.length===2,'browser task saved');
 assert.deepEqual(savedTasks[1],savedTasks[0]);
 console.log('Browser task:',JSON.stringify({calls:taskCalls,wall_ms:performance.now()-taskStart}));

 // Trusted input supplies activation for popups, new tabs and native choosers.
 const trusted=await browser('navigate',{url:browserUrl+'trusted'});
 const trustedTab=trusted.snapshot.tab_id;
 const trustedRef=label=>trusted.snapshot.elements.find(e=>e.label===label).ref;
 const clickPopup=await browser('click',{tab_id:trustedTab,ref:trustedRef('Open popup')});
 assert.equal(clickPopup.input_mode,'trusted');
 await waitFor(()=>siteEvents.some(e=>e.popup==='trusted'),'trusted popup activation');
 let tabs=(await browser('tabs')).snapshot.tabs;
 const popup=tabs.find(t=>t.url===browserUrl+'popup');assert(popup,'window.open created a real tab');
 await browser('tabs_close',{tab_id:popup.id});
 await browser('click',{tab_id:trustedTab,ref:trustedRef('New tab link')});
 tabs=(await browser('tabs')).snapshot.tabs;
 const blank=tabs.find(t=>t.url===browserUrl+'blank');assert(blank,'target=_blank opened a tab');
 await browser('tabs_close',{tab_id:blank.id});
 const overlay=await browser('click',{tab_id:trustedTab,ref:trustedRef('Covered target')});
 assert.equal(overlay.status,'refused',JSON.stringify(overlay));assert.match(overlay.reason,/overlay_mismatch/);
 assert(!siteEvents.some(e=>e.covered));
 await browser('click',{tab_id:trustedTab,ref:trustedRef('Choose file')});
 await waitFor(()=>siteEvents.some(e=>e.file==='true'&&e.activation==='true'),'file chooser trusted activation');
 const chooser=await call('computer',{tool:'list_windows',arguments:{}});
 assert.match(JSON.stringify(chooser),/Open File|Open files|Choose.*[Ff]ile|File.*[Uu]pload/,'native file chooser opened');
 await computer('press_key',{key:'ESC'});
 // Repeat new-document input to catch compositor/focus races.
 for(let round=0;round<5;round++){
 // Child frame refs are routed independently, including cross-origin documents.
 observed=await browser('navigate',{url:browserUrl+'frames'});
 for(let n=0;n<20&&!observed.snapshot.elements.some(e=>e.label==='Embedded name');n++){await delay(50);observed=await browser('snapshot');}
 assert(observed.snapshot.frames.length>=2,JSON.stringify(observed));
 const embedded=observed.snapshot.elements.find(e=>e.label==='Embedded name');assert(embedded);
 assert(!embedded.ref.startsWith('f0:'));
 const password=observed.snapshot.elements.find(e=>e.label==='Embedded password');
 assert.equal((await browser('type',{ref:password.ref,text:'refused'})).status,'refused');
 assert(!JSON.stringify(observed).includes('iframe-private-value'));
 observed=await browser('type',{ref:embedded.ref,text:`Frame works ${round}`});
 assert.equal(observed.status,'ok',JSON.stringify(observed));
 const submit=observed.snapshot.elements.find(e=>e.label==='Submit embedded');assert(submit,JSON.stringify(observed));
 const submitted=await browser('click',{ref:submit.ref});
 assert.equal(submitted.status,'ok',JSON.stringify(submitted));
 await waitFor(()=>siteEvents.filter(e=>e.frame!==undefined).length>round,'cross-origin form submitted');
 assert.equal(siteEvents.filter(e=>e.frame!==undefined).at(-1).frame,`Frame works ${round}`);
 }
 observed=await browser('navigate',{url:browserUrl+'large'});
 const allRefs=[];let offset=0;
 for(let n=0;n<100;n++){
  const page=await browser('snapshot',{query:{role:'group'},offset});assert.equal(page.status,'ok');
  assert(Buffer.byteLength(JSON.stringify(page))<9000);
  allRefs.push(...page.snapshot.elements.map(e=>e.ref));
  if(!page.snapshot.more.elements)break;
  assert(page.snapshot.next_offset>offset);offset=page.snapshot.next_offset;
 }
 assert.equal(allRefs.length,500);assert.equal(new Set(allRefs).size,500);
 const last=await browser('snapshot',{query:{label:'Row 499'}});
 assert.equal(last.snapshot.elements.length,1);
 const scoped=await browser('snapshot',{scope:last.snapshot.elements[0].ref});
 assert.deepEqual(scoped.snapshot.elements.map(e=>e.label),['Child 499']);
 console.log('Trusted input, popup, new tab, file chooser, overlay refusal, cross-origin frame and 500-row paging: passed');
 observed=await browser('navigate',{url:browserUrl});

 // Stop preempts a quiet 30s cua call, shell process group and gateway stream.
 const stopTimes={};
 for(const scenario of ['computer','exec','gateway']){
  let pending;
  if(scenario==='computer'){
   for(const pid of await fs.readdir('/proc')){
    if(!/^\d+$/.test(pid))continue;
    const args=await fs.readFile(`/proc/${pid}/cmdline`).then(b=>b.toString().split(/[\0\s]+/),()=>[]);
    if(args[0]==='/opt/nyxid/cua/cua-driver'&&args.includes('mcp'))process.kill(Number(pid),'SIGSTOP');
   }
   pending=call('computer',{tool:'get_desktop_state',arguments:{}});
  }else{
   const command=scenario==='exec'?'sleep 30':'curl --no-buffer --silent --header "Authorization: Bearer $NYXID_GATEWAY_TOKEN" "$NYXID_GATEWAY_URL/s/fixture/stream"';
   pending=call('exec',{job_id:randomUUID(),command,services:[],timeout_secs:30});
   if(scenario==='gateway')await waitFor(()=>gatewayCalls.length>0,'streaming gateway started');
  }
  await delay(50);
  const started=performance.now();
  assert.equal((await call('cancel',{conversation_id:conversationId,turn_id:turnId})).stopped,true);
  const stopped=await pending;
  assert.equal(stopped.error.code,12418,JSON.stringify(stopped));
  if(scenario==='gateway')await waitFor(()=>gatewayCancels.includes(gatewayCalls[0].replaceAll('-','')),'gateway cancellation',1000);
  stopTimes[scenario]=performance.now()-started;
  assert(stopTimes[scenario]<limits.stopMs,`${scenario} stop exceeded ${limits.stopMs} ms`);
  assert.equal((await call('computer',{tool:'get_desktop_state',arguments:{}})).error.code,12418,'late calls from stopped turn refused');
  turnId=randomUUID();
  const recovered=await call('computer',{tool:'list_windows',arguments:{}});
  assert(!recovered.error&&!recovered.isError,JSON.stringify(recovered));
 }
 console.log('Stop latency:',JSON.stringify(stopTimes));
 // Multiple driver crashes recover automatically, with no three/minute lockout.
 for(const killDelay of [0,10,100,0,10,100]){
  let killed=0;
  for(const pid of await fs.readdir('/proc')){
   if(!/^\d+$/.test(pid))continue;
   const args=await fs.readFile(`/proc/${pid}/cmdline`).then(b=>b.toString().split(/[\0\s]+/),()=>[]);
   if(args[0]==='/opt/nyxid/cua/cua-driver'&&args.includes('mcp')){process.kill(Number(pid),'SIGKILL');killed++;}
  }
  assert(killed>0,'crash test must kill a live cua session');
  await delay(killDelay);
  const restarting=await call('computer',{tool:'list_windows',arguments:{}});
  assert.equal(restarting.error?.code,12414,`cua crash after ${killDelay} ms: ${JSON.stringify(restarting)}`);assert(restarting.error.retry_after_ms>0);
  await delay(restarting.error.retry_after_ms);
  const recovered=await call('computer',{tool:'list_windows',arguments:{}});
  assert(!recovered.error&&!recovered.isError,`cua recovery after ${killDelay} ms: ${JSON.stringify(recovered)}`);
  assert(profile.computer_ready&&profile.computer_tools.includes('get_window_state'));
  console.log(`Cua crash/recovery at ${killDelay} ms: passed`);
 }
 // Real startup failures must be diagnosable, never generic 12407, and retryable.
 const chromiumBackup='/usr/bin/chromium.nyxid-e2e-backup';
 await fs.rename('/usr/bin/chromium',chromiumBackup);
 try {
  let unavailable=await browser('navigate',{url:browserUrl},'dev');
  assert.equal(unavailable.error?.code,12413,JSON.stringify(unavailable));
  assert.match(unavailable.error.message,/cannot start developer browser/);
  await fs.writeFile('/usr/bin/chromium',"#!/bin/sh\necho 'https://stderr-secret-fixture/ cookie=stderr-secret-fixture' >&2\nexit 42\n",{mode:0o755});
  unavailable=await browser('navigate',{url:browserUrl},'dev');
  assert.equal(unavailable.error?.code,12413,JSON.stringify(unavailable));
  assert.match(unavailable.error.message,/pipe|exited/);
  assert(!output.join('').includes('stderr-secret-fixture'),'browser diagnostics must not expose child stderr');
 } finally {await fs.rename(chromiumBackup,'/usr/bin/chromium');}
 let dev=await browser('navigate',{url:browserUrl},'dev');assert.equal(dev.status,'ok',JSON.stringify(dev));
 dev=await browser('navigate',{url:browserUrl+'frames'},'dev');
 let devName=dev.snapshot.elements.find(e=>e.label==='Embedded name');
 for(let n=0;n<20&&!devName;n++){await delay(50);dev=await browser('snapshot',{},'dev');devName=dev.snapshot.elements.find(e=>e.label==='Embedded name');}
 assert(devName,JSON.stringify(dev));
 const devPassword=dev.snapshot.elements.find(e=>e.label==='Embedded password');
 assert.equal((await browser('type',{ref:devPassword.ref,text:'refused'},'dev')).status,'refused');
 dev=await browser('type',{ref:devName.ref,text:'Dev frame works'},'dev');
 assert.equal(dev.input_mode,'trusted',JSON.stringify(dev));
 const devSubmit=dev.snapshot.elements.find(e=>e.label==='Submit embedded');assert(devSubmit,JSON.stringify(dev));
 const devSubmitted=await browser('click',{ref:devSubmit.ref},'dev');
 assert.equal(devSubmitted.status,'ok',JSON.stringify(devSubmitted));
 await waitFor(()=>siteEvents.some(e=>e.frame==='Dev frame works'),'dev cross-origin form submitted');
 assert.equal(siteEvents.filter(e=>e.frame!==undefined).at(-1).frame,'Dev frame works');
 dev=await browser('navigate',{url:browserUrl},'dev');
 dev=await browser('evaluate',{expression:"document.title + ': ' + (21 * 2)"},'dev');assert.equal(dev.evaluation.result.value,'Machine browser fixture: 42');
 assert.equal((await browser('evaluate',{expression:'1+1'})).error.code,12407,'secure browser never evaluates scripts');
 assert.equal((await call('fill_login',{browser:'dev',field:'password',allowed_origins:[browserUrl],value:'never-type-this'})).error.code,12413);
 const fileRefused=await browser('evaluate',{expression:"fetch('file:///var/lib/nyxid-machine/desktop/browser-profile/Default/Cookies').then(()=>false,()=>true)"},'dev');
 assert.equal(fileRefused.evaluation.result.value,true,'dev browser cannot fetch secure profile');
 assert.notEqual((await browser('navigate',{url:'file:///etc/passwd'},'dev')).status,'ok');
 dev=await browser('navigate',{url:browserUrl},'dev');assert.equal(dev.status,'ok',JSON.stringify(dev));
 assert((await browser('console',{},'dev')).console.some(row=>JSON.stringify(row).includes('fixture loaded')));
 assert((await browser('network',{},'dev')).network.some(row=>row.url?.endsWith('/loaded')));
 assert((await browser('screenshot',{},'dev')).content.some(c=>c.type==='image'&&c.mimeType==='image/jpeg'));
 const securePath='/var/lib/nyxid-machine/desktop/browser-profile';
 assert.notEqual(spawnSync('runuser',['-u','devbrowser','--','cat',`${securePath}/Default/Cookies`]).status,0);
 // Direct container launch relies on distinct UIDs and the existing Chromium
 // sandbox, not bwrap mounts. Exercise actual filesystem/socket operations.
 const devBoundary=spawnSync('runuser',['-u','devbrowser','--','python3','-c',`
import os,socket,json
for path in ['/var/lib/nyxid-machine/desktop/browser-profile','/var/lib/nyxid-machine/node','/home/browser']:
 try: os.listdir(path)
 except PermissionError: pass
 else: raise AssertionError('devbrowser read protected directory: '+path)
for path in ['/var/lib/nyxid-machine/desktop/browser-profile/dev-write','/var/lib/nyxid-machine/node/dev-write','/workspace/dev-write','/var/lib/nyxid-machine-update/dev-write']:
 try: open(path,'w')
 except PermissionError: pass
 else: raise AssertionError('devbrowser wrote protected path: '+path)
for path in ['/var/lib/nyxid-machine/node/config.toml','/etc/chromium/policies/managed/nyxid.json','/etc/chromium/native-messaging-hosts/dev.nyxid.machine_filler.json','/opt/nyxid/machine-browser/native-host','/opt/nyxid/machine-browser/nyxid-native-host']:
 try: open(path,'rb')
 except PermissionError: pass
 else: raise AssertionError('devbrowser read protected file: '+path)
s=socket.socket(socket.AF_UNIX)
try: s.connect('/var/lib/nyxid-machine/desktop/browser-run/filler.sock')
except PermissionError: pass
else: raise AssertionError('devbrowser reached saved-login native host')
p='/etc/chromium/policies/managed/nyxid-dev.json'
assert not os.access(p,os.W_OK)
policy=json.load(open(p));assert policy['RemoteDebuggingAllowed'] and policy['NativeMessagingBlocklist']==['*']
assert policy['URLBlocklist']==['file://*'] and 'ExtensionInstallForcelist' not in policy
`],{encoding:'utf8'});
 assert.equal(devBoundary.status,0,devBoundary.stderr);
 assert.notEqual(spawnSync('runuser',['-u','browser','--','cat','/etc/chromium/policies/managed/nyxid-dev.json']).status,0,'secure browser cannot read developer policy');
 const devRenderers=[];
 for(const pid of await fs.readdir('/proc')) {
  if(!/^\d+$/.test(pid))continue;
  const args=await fs.readFile(`/proc/${pid}/cmdline`).then(b=>b.toString().split(/[\0\s]+/),()=>[]);
  if(!args.includes('--type=renderer'))continue;
  const mapping=await fs.readFile(`/proc/${pid}/uid_map`,'utf8');
  if(!/\b1002\s+1\b/.test(mapping))continue;
  const status=await fs.readFile(`/proc/${pid}/status`,'utf8');
  assert.match(status,/NoNewPrivs:\s+1/);assert.match(status,/Seccomp:\s+2/);
  assert(status.match(/NSpid:\s+([^\n]+)/)[1].trim().split(/\s+/).length>=2);
  devRenderers.push(pid);
 }
 assert(devRenderers.length>0,'developer renderer retains Chromium namespace/seccomp sandbox');
 console.log('Developer UID, policy, credential/native-host boundaries and renderer sandbox: passed');
 assert.equal(await fs.access('/var/lib/nyxid-machine/desktop/dev-browser-profile/DevToolsActivePort').then(()=>true,()=>false),false);
 // X11 clients must not share trust across these browser users.
 for(const [user,display,authority] of [['devbrowser',':99','/var/lib/nyxid-machine/desktop/Xauthority'],['browser',':100','/home/devbrowser/.Xauthority']]) {
  const denied=spawnSync('runuser',['-u',user,'--','env',`DISPLAY=${display}`,`XAUTHORITY=${authority}`,'xdpyinfo'],{encoding:'utf8'});
  assert.notEqual(denied.status,0);assert.match(denied.stderr,/authoriz|authentication|unable to open display/i);
 }
 const devSession=randomUUID();
 if(process.env.NYXID_TEST_SCREENSHOT_DIR)screenshotTargets.set(devSession.replaceAll('-',''),process.env.NYXID_TEST_SCREENSHOT_DIR+'/dev-fixture.jpg');
 assert.equal((await call('desktop_open',{display:'dev',session_id:devSession})).streaming,true);
 await waitFor(()=>frames.some(f=>f.kind===1&&f.session===devSession.replaceAll('-','')),'dev display stream');
 await call('desktop_control',{display:'dev',session_id:devSession,viewer_id:'dev-owner',owner:true,revision:1});
 assert.equal((await browser('snapshot',{},'dev')).error.code,12408);
 assert.equal((await browser('snapshot')).status,'ok','secure display remains independently usable');
 await call('desktop_control',{display:'dev',session_id:devSession,viewer_id:'dev-owner',owner:false,revision:2});
 await call('desktop_close',{display:'dev',session_id:devSession});
 console.log('Independent display streams and mutual X authentication refusal: passed');
 // Bring the secure browser back to the visible foreground for cua/desktop.
 await browser('tabs_switch',{tab_id:observed.snapshot.tab_id});
 const session=randomUUID();
 if(process.env.NYXID_TEST_SCREENSHOT_DIR)screenshotTargets.set(session.replaceAll('-',''),process.env.NYXID_TEST_SCREENSHOT_DIR+'/secure-fixture.jpg');
 await call('desktop_open',{session_id:session});
 await waitFor(()=>frames.some(f=>f.kind===1&&f.session===session.replaceAll('-','')),'secure display frame');
 const agentDrivers=[];
 for(const pid of await fs.readdir('/proc')) {
  if(!/^\d+$/.test(pid))continue;
  const args=await fs.readFile(`/proc/${pid}/cmdline`).then(b=>b.toString().split(/[\0\s]+/),()=>[]);
  if(args[0]==='/opt/nyxid/cua/cua-driver'&&args.includes('mcp'))agentDrivers.push(Number(pid));
 }
 assert(agentDrivers.length>0);
 for(const pid of agentDrivers)process.kill(pid,'SIGSTOP');
 const slowComputer=call('computer',{tool:'get_desktop_state',arguments:{}});
 // A 5 MiB write is deliberately stalled after 4 MiB. The worker is live,
 // blocked on input, and must be killed without delaying the owner's takeover.
 const pendingBytes=randomBytes(5*1024*1024);
 const large=request('save_attachment',{path:'/workspace/preempted.bin',max_bytes:pendingBytes.length,size:pendingBytes.length,sha256:hash(pendingBytes)});
 large.type='proxy_upload';
 const interrupted=new Promise(resolve=>transfers.set(large.request_id,{resolve:()=>resolve(false),reject:()=>resolve(true),chunks:[],size:0}));
 socket.send(JSON.stringify(large));
 for(let offset=0;offset<4*1024*1024;offset+=65536){
  const packet=Buffer.alloc(30+65536);packet.write('NYXM');packet[4]=8;
  Buffer.from(large.request_id.replaceAll('-',''),'hex').copy(packet,6);packet.writeBigUInt64BE(BigInt(offset/65536),22);pendingBytes.copy(packet,30,offset,offset+65536);socket.send(packet);
 }
 await delay(50);
 const takeoverStart=performance.now();
 const taken=await call('desktop_control',{session_id:session,viewer_id:'test-owner',owner:true,revision:1});
 const takeoverMs=performance.now()-takeoverStart;
 assert(takeoverMs<=limits.takeoverMs,`owner takeover took ${takeoverMs} ms (ceiling ${limits.takeoverMs} ms)`);
 assert.equal((await slowComputer).error.code,12408,'late cua result discarded');
 assert.equal(await interrupted,true,'in-flight large file worker cancelled');
 for(const pid of agentDrivers){
  const deadline=performance.now()+limits.stopMs;
  while(await fs.access(`/proc/${pid}`).then(()=>true,()=>false)){
   assert(performance.now()<deadline,'agent cua session killed and reaped');
   await delay(5);
  }
 }
 assert.equal(taken.controller,'owner');
 const denied=await call('exec',{job_id:randomUUID(),conversation_id:randomUUID(),command:'true',services:[]});
 assert.equal(denied.error.code,12408);
 for(const [operation,parameters]of [['read_file',{path:'/workspace/transfer.bin'}],['computer',{tool:'get_desktop_state',arguments:{}}]])assert.equal((await call(operation,parameters)).error.code,12408);
 const ownerSecret=randomBytes(20).toString('hex');
 await call('desktop_input',{session_id:session,viewer_id:'test-owner',revision:1,tool:'type_text',arguments:{text:ownerSecret}});
 assert(!JSON.stringify(results).includes(ownerSecret));assert(!output.join('').includes(ownerSecret));
 await call('desktop_control',{session_id:session,viewer_id:'test-owner',owner:false,revision:2});
 assert.equal((await call('exec',{job_id:randomUUID(),conversation_id:randomUUID(),command:'true',services:[]})).exit_code,0);
 assert(!(await fs.readdir('/workspace')).some(name=>name.startsWith('.nyxid-')||name==='preempted.bin'),'cancelled atomic writes leave no file or temporary file');

 await computer('hotkey',{keys:['CTRL','L']});await computer('type_text',{text:origin+'/performance'});await computer('press_key',{key:'ENTER'});await delay(1000);
 const cuaSamples={click:[],type_text:[],get_window_state:[]};
 let axSample;
 for(let n=0;n<10;n++)for(const tool of Object.keys(cuaSamples)){
  const started=performance.now();
  const result=tool==='get_window_state'
   ?await call('computer',{tool,arguments:{pid:win.pid,window_id:win.window_id,include_screenshot:false,timeout_ms:limits.axWalkMs}})
   :await computer(tool,tool==='click'?{x:200,y:170,delivery_mode:'foreground'}:{text:'sample '});
  assert(!result.error&&!result.isError,JSON.stringify(result));
  cuaSamples[tool].push(performance.now()-started);
  if(tool==='get_window_state')axSample=result;
 }
 assert(!axSample.structuredContent.degraded_reason);
 assert(!JSON.stringify(axSample).includes('unsupported command-line flag'),'no Chromium warning infobar');
 assert(!output.join('').includes('could not activate the persistent AT-SPI listener'));
 console.log('AX element count:',axSample.structuredContent.elements.length);
 for(const [tool,ms]of Object.entries(cuaSamples)){ms.sort((a,b)=>a-b);console.log(`${tool}: p50 ${ms[4].toFixed(2)} ms; p95 ${ms[9].toFixed(2)} ms`);}
 await call('desktop_control',{session_id:session,viewer_id:'test-owner',owner:true,revision:3});
 const input=(tool,args)=>call('desktop_input',{session_id:session,viewer_id:'test-owner',revision:3,tool,arguments:args});
 await input('click',{x:1150,y:600,delivery_mode:'foreground'});await delay(2500);
 const performanceSamples=[await measureFrames('idle',5000)];
 await input('click',{x:200,y:160,delivery_mode:'foreground'});
 performanceSamples.push(await measureFrames('typing',5000,()=>input('type_text',{text:'benchmark '})));
 // Continuous acknowledged scrolling measures changed-frame capacity; adding a
 // 200ms pause after each driver action would cap the source below two updates/s.
 // Reverse before reaching the page edge so an idle bottom is not measured as
 // a scrolling workload. Keep action counts beside frame counts for diagnosis.
 let scrolls=0;
 performanceSamples.push(await measureFrames('scrolling',5000,()=>input('scroll',{x:1150,y:650,direction:Math.floor(scrolls++/6)%2?'up':'down',amount:3,by:'line'})));
 const latencies=[];
 for(let n=0;n<10;n++){
  const start=performance.now(),prior=frames.length;
  await input('scroll',{x:1150,y:650,direction:n%2?'up':'down',amount:3,by:'line'});
  await waitFor(()=>frames.slice(prior).some(f=>f.kind===1),'updated frame',5000);
  latencies.push(frames.slice(prior).find(f=>f.kind===1).at-start);
 }
 latencies.sort((a,b)=>a-b);
 console.log('Desktop measurements:',JSON.stringify({scenarios:performanceSamples,input_to_frame_ms:{p50:latencies[4],p95:latencies[9]}}));
 for(const sample of performanceSamples.filter(s=>s.scenario!=='idle'))assert(sample.fps>=limits.fps,`${sample.scenario}: ${sample.fps} fps below ${limits.fps}`);
 assert(performanceSamples[0].bytes_per_second<1024,'idle bandwidth should be near zero');
 assert(latencies[9]<=limits.inputMs,`input-to-frame p95 ${latencies[9]} ms exceeds ${limits.inputMs} ms`);
 await call('desktop_control',{session_id:session,viewer_id:'test-owner',owner:false,revision:4});
 let ownerInputSeq=1n;
 const sendOwnerBinary=(revision,tool,arguments_)=>{
  const signedInput=request('desktop_input',{display:'secure',session_id:session,context_id:null,viewer_id:'test-owner',revision,tool,arguments:arguments_});
  const payload=Buffer.from(JSON.stringify(signedInput));
  const packet=Buffer.alloc(30+payload.length);
  packet.write('NYXM');packet[4]=2;packet[5]=0;
  Buffer.from(session.replaceAll('-',''),'hex').copy(packet,6);
  packet.writeBigUInt64BE(ownerInputSeq++,22);
  payload.copy(packet,30);
  socket.send(packet);
 };
 // Issue #3385: owner takeover HTML5 drag-and-drop on Linux XTest must deliver
 // paced held motion events and settle on the target so Chromium fires
 // dragenter/dragover/drop and moves the card, both on initial takeover (via
 // the production binary Kind::Input frame path) and after hand-back + reopen.
 for(const [round,takeRev,releaseRev,useBinary,durationMs,dropEdge] of [
  ['1',5,6,true,420,false],
  ['2',7,8,false,0,true]
 ]){
  const before=siteEvents.length;
  const nav=await browser('navigate',{url:`${browserUrl}kanban?round=${round}`});
  assert.equal(nav.status,'ok',`kanban round ${round} navigate: ${JSON.stringify(nav)}`);
  await waitFor(()=>siteEvents.slice(before).some(e=>e.kanban==='ready'&&e.round===round),`kanban round ${round} ready`,15000);
  const ready=siteEvents.slice(before).find(e=>e.kanban==='ready'&&e.round===round);
  const dragArgs={
   from_x:Number(ready.from_x),
   from_y:Number(ready.from_y),
   to_x:Number(dropEdge?ready.edge_x:ready.to_x),
   to_y:Number(ready.to_y),
   button:'left',
   duration_ms:durationMs
  };
  await call('desktop_control',{session_id:session,viewer_id:'test-owner',owner:true,revision:takeRev});
  if(useBinary){
   sendOwnerBinary(takeRev,'drag',dragArgs);
  }else{
   const dragged=await call('desktop_input',{session_id:session,viewer_id:'test-owner',revision:takeRev,tool:'drag',arguments:dragArgs});
   assert.equal(dragged.accepted,true,`kanban round ${round} desktop_input: ${JSON.stringify(dragged)}`);
  }
  try{
   await waitFor(()=>siteEvents.slice(before).some(e=>e.kanban==='dragend'&&e.round===round),`kanban round ${round} dragend`,15000);
  }catch(error){
   const recorded=siteEvents.slice(before).filter(e=>e.round===round&&e.kanban!=='ready');
   console.error(`Kanban round ${round} timeout:`,JSON.stringify({drag_args:dragArgs,ready,events:recorded}));
   throw new Error(`${error.message}; drag_args=${JSON.stringify(dragArgs)}; events=${JSON.stringify(recorded)}`);
  }
  const roundEvents=siteEvents.slice(before).filter(e=>e.round===round&&e.kanban!=='ready');
  const names=roundEvents.map(e=>e.kanban);
  const end=roundEvents.find(e=>e.kanban==='dragend');
  for(const expected of ['pointerdown','dragstart','dragenter','drop','dragend']){
   assert(names.includes(expected),`kanban round ${round} missing ${expected}; got ${JSON.stringify(roundEvents)}`);
  }
  assert.equal(end.parent,'assigned',`kanban round ${round} card parent: ${JSON.stringify(roundEvents)}`);
  assert.equal(end.pending,'0',`kanban round ${round} pending count: ${JSON.stringify(roundEvents)}`);
  assert.equal(end.assigned,'1',`kanban round ${round} assigned count: ${JSON.stringify(roundEvents)}`);
  assert.equal(end.title,'Ticket 44 assigned',`kanban round ${round} title: ${JSON.stringify(roundEvents)}`);
  await call('desktop_control',{session_id:session,viewer_id:'test-owner',owner:false,revision:releaseRev});
 }
 console.log('Owner takeover HTML5 drag-and-drop (binary Kind::Input + re-takeover edge drop): passed');
 // Issues #3411 and #3413: verify exact click counts (double/triple click via
 // one count=1 frame per press, plus standalone count=2) and immediate typing
 // after Ctrl+L (0 ms burst) over the production binary Kind::Input path.
 {
  const ownerInputStart=performance.now();
  const beforeReady=siteEvents.length;
  const nav=await browser('navigate',{url:`${browserUrl}owner-input`});
  assert.equal(nav.status,'ok',`owner-input navigate: ${JSON.stringify(nav)}`);
  await waitFor(()=>siteEvents.slice(beforeReady).some(e=>e.owner_input==='ready'),'owner-input ready',15000);
  const ready=siteEvents.slice(beforeReady).find(e=>e.owner_input==='ready');
  const bx=Number(ready.btn_x),by=Number(ready.btn_y),bodyX=Number(ready.body_x),bodyY=Number(ready.body_y);
  await call('desktop_control',{session_id:session,viewer_id:'test-owner',owner:true,revision:9});

  // Double-click via two count=1 frames -> exactly 2 click events (detail 1, 2) and 1 dblclick.
  const beforeDbl=siteEvents.length;
  sendOwnerBinary(9,'click',{x:bx,y:by,button:'left',count:1});
  await delay(100);
  sendOwnerBinary(9,'click',{x:bx,y:by,button:'left',count:1});
  await waitFor(()=>siteEvents.slice(beforeDbl).some(e=>e.owner_input==='dblclick'),'owner double-click',5000);
  await delay(300);
  const dblClicks=siteEvents.slice(beforeDbl).filter(e=>e.owner_input==='click');
  const dblEvents=siteEvents.slice(beforeDbl).filter(e=>e.owner_input==='dblclick');
  assert.deepEqual(dblClicks.map(e=>e.detail),['1','2'],`double-click count mismatch: ${JSON.stringify(dblClicks)}`);
  assert.equal(dblEvents.length,1,`expected 1 dblclick: ${JSON.stringify(dblEvents)}`);

  // Triple-click via three count=1 frames after the 500 ms window -> exactly 3 clicks (detail 1, 2, 3).
  await delay(350);
  const beforeTriple=siteEvents.length;
  for(let n=0;n<3;n++){
   sendOwnerBinary(9,'click',{x:bx,y:by,button:'left',count:1});
   if(n<2)await delay(80);
  }
  await waitFor(()=>siteEvents.slice(beforeTriple).filter(e=>e.owner_input==='click').length>=3,'owner triple-click',5000);
  await delay(250);
  const tripleClicks=siteEvents.slice(beforeTriple).filter(e=>e.owner_input==='click');
  assert.deepEqual(tripleClicks.map(e=>e.detail),['1','2','3'],`triple-click count mismatch: ${JSON.stringify(tripleClicks)}`);

  // Standalone count=2 frame keeps its two-click meaning for direct/cua callers.
  await delay(350);
  const beforeCount2=siteEvents.length;
  sendOwnerBinary(9,'click',{x:bx,y:by,button:'left',count:2});
  await waitFor(()=>siteEvents.slice(beforeCount2).filter(e=>e.owner_input==='click').length>=2,'owner standalone count=2',5000);
  await delay(200);
  const count2Clicks=siteEvents.slice(beforeCount2).filter(e=>e.owner_input==='click');
  assert.equal(count2Clicks.length,2,`standalone count=2 mismatch: ${JSON.stringify(count2Clicks)}`);

  // Ctrl+L immediately followed (0 ms gap) by character-by-character URL typing + Enter.
  // Before the post-hotkey settle guard, Chromium dispatched 'h' to the page before
  // focusing the omnibox and searched 'ttp://...'.
  for(const trial of ['1','2','3','4']){
   const targetUrl=`${browserUrl}owner-ticket?trial=${trial}`;
   const beforeTrial=siteEvents.length;
   sendOwnerBinary(9,'click',{x:bodyX,y:bodyY,button:'left',count:1});
   await delay(100);
   sendOwnerBinary(9,'hotkey',{keys:['CTRL','L']});
   for(const ch of targetUrl){
    sendOwnerBinary(9,'type_text',{text:ch});
    await delay(8);
   }
   sendOwnerBinary(9,'press_key',{key:'ENTER'});
   await waitFor(()=>siteEvents.slice(beforeTrial).some(e=>e.owner_input==='ticket_load'&&e.trial===trial),`Ctrl+L immediate typing trial ${trial}`,10000);
   const leakedH=siteEvents.slice(beforeTrial).filter(e=>(e.owner_input==='keydown'||e.owner_input==='ticket_keydown')&&e.key==='h');
   assert.deepEqual(leakedH,[],`trial ${trial} leaked 'h' to page before omnibox focused: ${JSON.stringify(leakedH)}`);
  }
  await call('desktop_control',{session_id:session,viewer_id:'test-owner',owner:false,revision:10});
  console.log(`Owner click counts + Ctrl+L immediate typing (4 trials): passed in ${(performance.now()-ownerInputStart).toFixed(0)} ms`);
 }
 // Issue #3426: owner pastes over 8,192 characters (including multi-byte UTF-8,
 // quotes, backslashes, and newlines) split into ordered binary Kind::Input
 // frames must arrive complete without truncation, and over-limit frames must
 // emit a metadata-only input_error on the desktop activity stream.
 const pasteBefore=siteEvents.length,pastePostsBefore=pastePosts.length;
 const pasteNav=await browser('navigate',{url:`${browserUrl}owner-paste`});
 assert.equal(pasteNav.status,'ok',`owner-paste navigate: ${JSON.stringify(pasteNav)}`);
 await waitFor(()=>siteEvents.slice(pasteBefore).some(e=>e.paste==='ready'),'owner-paste ready',15000);
 const pasteReady=siteEvents.slice(pasteBefore).find(e=>e.paste==='ready');
 const pasteMarker='HANDOVER-END-SIGN-OFF-3426';
 const pasteUnit='shift "alpha\\beta" ok\n';
 let pastePrefix='HANDOVER-START-3426\n';
 while(Buffer.byteLength(pastePrefix,'utf8')+Buffer.byteLength(pasteUnit,'utf8')<=8190)pastePrefix+=pasteUnit;
 while(Buffer.byteLength(pastePrefix,'utf8')<8190)pastePrefix+='x';
 const pastePayload=`${pastePrefix}交接日志é\n${'tail-line "ok\\done"\n'.repeat(68)}${pasteMarker}`;
 assert(pastePayload.length>9383,`expected >9383 chars, got ${pastePayload.length}`);
 assert(Buffer.byteLength(pastePayload,'utf8')<=16384,'expected <=16384 UTF-8 bytes');
 const pasteChunks=[];
 {
  const wrapperBytes=Buffer.byteLength(JSON.stringify({tool:'type_text',arguments:{text:''}}),'utf8');
  let start=0,idx=0,utf8=0,jsonBytes=0;
  for(const ch of pastePayload){
   const chUtf8=Buffer.byteLength(ch,'utf8');
   const chJson=Buffer.byteLength(JSON.stringify(ch),'utf8')-2;
   if(idx>start&&(utf8+chUtf8>8192||jsonBytes+chJson>16384-wrapperBytes)){
    pasteChunks.push(pastePayload.slice(start,idx));
    start=idx;utf8=0;jsonBytes=0;
   }
   utf8+=chUtf8;jsonBytes+=chJson;idx+=ch.length;
  }
  if(idx>start)pasteChunks.push(pastePayload.slice(start,idx));
 }
 assert(pasteChunks.length>=2,`expected multiple chunks, got ${pasteChunks.length}`);
 assert.equal(pasteChunks.join(''),pastePayload);
 assert.equal(Buffer.byteLength(pasteChunks[0],'utf8'),8190,'multi-byte char straddling 8192 must stay intact');
 assert(pasteChunks[1].startsWith('交接日志é'));
 const framesBeforePaste=frames.length;
 assert.equal((await call('desktop_open',{session_id:session,refresh_frame:true})).streaming,true);
 await waitFor(()=>frames.slice(framesBeforePaste).some(f=>f.kind===1&&f.session===session.replaceAll('-','')),'owner-paste desktop frame',15000);
 assert.equal((await call('desktop_control',{session_id:session,viewer_id:'test-owner',owner:true,revision:11})).controller,'owner');
 sendOwnerBinary(11,'click',{x:Number(pasteReady.x),y:Number(pasteReady.y),button:'left',count:1});
 await waitFor(()=>siteEvents.slice(pasteBefore).some(e=>e.paste==='focused'),'owner-paste textarea focused',15000);
 const pasteInputErrors=since=>frames.slice(since).flatMap(f=>{
  if(f.kind!==11||f.session!==session.replaceAll('-','')||!f.payload)return [];
  try{
   const msg=JSON.parse(f.payload);
   return msg.event==='input_error'?[msg]:[];
  }catch{return [];}
 });
 const pasteErrorsStart=frames.length;
 // Send all chunks back-to-back without sleeping to verify strict ordered FIFO execution.
 for(const chunk of pasteChunks)sendOwnerBinary(11,'type_text',{text:chunk});
 sendOwnerBinary(11,'click',{x:Number(pasteReady.submit_x),y:Number(pasteReady.submit_y),button:'left',count:1});
 try{
  await waitFor(()=>pastePosts.length>pastePostsBefore,'owner-paste submission received',45000);
 }catch(error){
  const inputErrors=pasteInputErrors(pasteErrorsStart);
  console.error('Owner-paste submission timeout input_error frames:',JSON.stringify(inputErrors));
  throw new Error(`${error.message}; input_errors=${JSON.stringify(inputErrors)}`);
 }
 {
  const got=String(pastePosts.at(-1));
  if(got!==pastePayload){
   const inputErrors=pasteInputErrors(pasteErrorsStart);
   console.error('Owner-paste mismatch input_error frames:',JSON.stringify(inputErrors));
   let i=0;
   while(i<Math.min(got.length,pastePayload.length)&&got[i]===pastePayload[i])i++;
   const around=text=>JSON.stringify(text.slice(Math.max(0,i-40),i+40));
   assert.fail(`remote textarea must receive full multi-chunk paste verbatim: got ${got.length} chars, expected ${pastePayload.length}; first difference at ${i}: got ${around(got)} expected ${around(pastePayload)}; input_errors=${JSON.stringify(inputErrors)}`);
  }
 }
 // Short single non-ASCII owner `type_text` (QA #3443 mixed CJK+ASCII note, 35 UTF-8 bytes)
 // into the same textarea: verify exact UTF-8 bytes arrive verbatim.
 const shortNonAscii='已签收 TKT-344301-final-approved';
 assert.equal(Buffer.byteLength(shortNonAscii,'utf8'),35);
 const shortPostsBefore=pastePosts.length,shortErrorsStart=frames.length,shortClickBefore=siteEvents.length;
 sendOwnerBinary(11,'click',{x:Number(pasteReady.x),y:Number(pasteReady.y),button:'left',count:1});
 // Select-all only after the page has handled the click; otherwise Chromium can
 // apply Ctrl+A before the click moves focus back from the submit button.
 await waitFor(()=>siteEvents.slice(shortClickBefore).some(e=>e.paste==='clicked'),'owner-paste textarea click handled before select-all',15000);
 sendOwnerBinary(11,'hotkey',{keys:['CTRL','A']});
 sendOwnerBinary(11,'press_key',{key:'BACKSPACE'});
 sendOwnerBinary(11,'type_text',{text:shortNonAscii});
 sendOwnerBinary(11,'click',{x:Number(pasteReady.submit_x),y:Number(pasteReady.submit_y),button:'left',count:1});
 try{
  await waitFor(()=>pastePosts.length>shortPostsBefore,'owner short non-ASCII type_text submission received',15000);
 }catch(error){
  const inputErrors=pasteInputErrors(shortErrorsStart);
  console.error('Owner short non-ASCII type_text timeout input_error frames:',JSON.stringify(inputErrors));
  throw new Error(`${error.message}; input_errors=${JSON.stringify(inputErrors)}`);
 }
 {
  const gotShort=String(pastePosts.at(-1));
  if(gotShort!==shortNonAscii||Buffer.compare(Buffer.from(gotShort,'utf8'),Buffer.from(shortNonAscii,'utf8'))!==0){
   const inputErrors=pasteInputErrors(shortErrorsStart);
   console.error('Owner short non-ASCII type_text mismatch input_error frames:',JSON.stringify(inputErrors));
   assert.fail(`remote textarea must receive short non-ASCII type_text verbatim: got ${JSON.stringify(gotShort)} (${Buffer.byteLength(gotShort,'utf8')} bytes) expected ${JSON.stringify(shortNonAscii)} (${Buffer.byteLength(shortNonAscii,'utf8')} bytes); input_errors=${JSON.stringify(inputErrors)}`);
  }
 }
 // Unfocused non-ASCII paste must not silently succeed: Chromium never requests
 // CLIPBOARD text when no editable field is focused, so the node must emit
 // paste_not_accepted, log a metadata-only deadline_expired warning, and never
 // fall back to typing.
 const unfocusedText='未聚焦文本-UNFOCUSED-3443';
 const notAcceptedBefore=frames.length,unfocusedPostsBefore=pastePosts.length;
 sendOwnerBinary(11,'click',{x:Number(pasteReady.blur_x),y:Number(pasteReady.blur_y),button:'left',count:1});
 sendOwnerBinary(11,'type_text',{text:unfocusedText});
 await waitFor(()=>pasteInputErrors(notAcceptedBefore).some(msg=>msg.tool===''&&msg.input_tool==='type_text'&&msg.reason==='paste_not_accepted'),'unfocused non-ASCII paste emits paste_not_accepted',20000);
 sendOwnerBinary(11,'click',{x:Number(pasteReady.submit_x),y:Number(pasteReady.submit_y),button:'left',count:1});
 await waitFor(()=>pastePosts.length>unfocusedPostsBefore,'post-refusal textarea check submission received',15000);
 assert.equal(pastePosts.at(-1),shortNonAscii,'refused clipboard paste must not fall back to typing into the textarea');
 assert(output.join('').includes('deadline_expired'),'node must log metadata-only deadline_expired warning on unaccepted paste');
 const errorsBefore=frames.length;
 sendOwnerBinary(11,'type_text',{text:'z'.repeat(8193)});
 await waitFor(()=>frames.slice(errorsBefore).some(f=>{
  if(f.kind!==11||f.session!==session.replaceAll('-','')||!f.payload)return false;
  try{
   const msg=JSON.parse(f.payload);
   return msg.tool===''&&msg.event==='input_error'&&msg.input_tool==='type_text'&&msg.reason==='text_limit_exceeded'&&msg.limit_bytes===8192;
  }catch{return false;}
 }),'over-limit type_text refusal emitted on desktop activity stream',15000);
 assert.equal((await call('desktop_control',{session_id:session,viewer_id:'test-owner',owner:false,revision:12})).controller,'agent');
 for(const secretText of [pasteMarker,'已签收','TKT-344301','未聚焦文本','UNFOCUSED-3443']){
  assert(!output.join('').includes(secretText),`node logs must not contain owner-pasted text (${secretText})`);
 }
 console.log(`Owner long paste (${pastePayload.length} chars / ${Buffer.byteLength(pastePayload,'utf8')} UTF-8 bytes across ${pasteChunks.length} binary chunks + short 35-byte CJK + unfocused paste_not_accepted + over-limit refusal): passed`);
 // Enroll only after the legacy regression matrix: v1 remains functional until
 // an explicit restricted assignment is installed, then cannot widen it.
 assert(profile.authority_versions.includes(2));
 const identity={require_v2:true,context_id:randomUUID(),generation:1,mode:'shared_legacy',agent_id:randomUUID(),owner_id:randomUUID(),actor_id:randomUUID(),group_id:null,runtime_id:profile.runtime_id,conversation_id:conversationId,turn_id:turnId,revision:1,capabilities:{shell:true,files:false,browser:false,computer:false,developer_browser:false}};
 const authority=(changes={})=>({...identity,lease_id:randomUUID(),expires_at_ms:Date.now()+45000,...changes});
 assert.equal((await call('read_file',{path:'/workspace/transfer.bin'},authority())).error.code,12420,'signed file denial');
 const leased=authority(),leasedJob=randomUUID();
 const startedLease=await call('exec',{job_id:leasedJob,command:'sleep 60',background:true,services:[]},leased);
 assert.equal(startedLease.job_id,leasedJob,JSON.stringify(startedLease));
 const runningLease=await call('job',{job_id:leasedJob},authority());
 assert.equal(runningLease.status,'running',JSON.stringify(runningLease));
 assert.equal((await call('exec',{job_id:randomUUID(),command:'true',services:[]})).error.code,12419,'enrollment refuses v1 downgrade');
 await delay(50);
 assert.equal((await call('authority_renew',{}, {...leased,expires_at_ms:Date.now()+45000})).accepted,true);
 const oldSocket=socket,oldRuntime=profile.runtime_id,blipAt=performance.now();
 offlineUntil=Date.now()+7000;socket=undefined;oldSocket.terminate();
 await waitFor(()=>socket&&socket!==oldSocket&&socket.readyState===1,'authority reconnect after seven-second blip',30000);
 assert.equal(profile.runtime_id,oldRuntime,'socket recovery must preserve the runtime');
 const afterBlip=await call('job',{job_id:leasedJob},authority());
 assert.equal(afterBlip.status,'running','a brief WS outage must not cancel a long job');
 assert.equal((await call('authority_renew',{}, {...leased,expires_at_ms:Date.now()+45000})).accepted,true);
 console.log('Authority disconnect survived ms:',(performance.now()-blipAt).toFixed(2));
 const revokeAt=performance.now();
 assert.equal((await call('authority_revoke',{},authority({revision:2}))).accepted,true);
 let cancelled;
 for(let n=0;n<200;n++){
  cancelled=await call('job',{job_id:leasedJob},authority({revision:2}));
  if(cancelled.status==='finished')break;
  await delay(25);
 }
 assert.equal(cancelled.status,'finished',JSON.stringify(cancelled));
 console.log('Authority revoke-to-finished ms:',(performance.now()-revokeAt).toFixed(2));
 assert.equal((await call('authority_renew',{}, {...leased,expires_at_ms:Date.now()+45000})).error.code,12421,'revoked lease cannot renew');
 assert.equal((await call('exec',{job_id:randomUUID(),command:'true',services:[]},authority())).error.code,12421,'old revision cannot restart');
 // Signed authority consumes the 5s CLOCK_SKEW_MS budget before admission;
 // a deadline with no usable budget must fail, while 10s leaves a short 5s lease.
 const skewBudgetMs=5000;
 const exhausted=await call('exec',{job_id:randomUUID(),command:'true',services:[]},authority({revision:2,expires_at_ms:Date.now()+skewBudgetMs}));
 assert.equal(exhausted.error?.code,12421,'no usable skew budget refuses admission');
 assert.equal(exhausted.error?.reason,'authority_expired');
 const expiring=authority({revision:2,expires_at_ms:Date.now()+skewBudgetMs+5000}),expiryJob=randomUUID();
 const startedExpiry=await call('exec',{job_id:expiryJob,command:'sleep 60',background:true,services:[]},expiring);
 assert.equal(startedExpiry.job_id,expiryJob,JSON.stringify(startedExpiry));
 await delay(5200);
 let expired;
 for(let n=0;n<200;n++){
  expired=await call('job',{job_id:expiryJob},authority({revision:2}));
  if(expired.status==='finished')break;
  await delay(25);
 }
 assert.equal(expired.status,'finished','lack of renewal stops the background process');
 assert.equal((await call('exec',{job_id:randomUUID(),command:'true',services:[]},authority({revision:3}))).exit_code,0,'fresh revision recovers');
 console.log('Authority v2: capability denial, renewal, revocation, late renewal, expiry and v1 downgrade passed');
 await contexts({call,callWithReconnect,frames,profile,conversationId,turnId,origin,browserUrl,certificate:`${testDirectory}/tls.crt`});
 // Clean stop (#3409) and unclean kill/start (#3408) recovery in the same container.
 const restartStarted=performance.now();
 const restartAuthority=(changes={})=>authority({
  revision:4,
  runtime_id:profile.runtime_id,
  capabilities:{shell:true,files:true,browser:true,computer:true,developer_browser:true},
  ...changes
 });
 async function restartEntrypoint(label){
  const previousRuntime=profile?.runtime_id;
  profile=undefined;
  child=spawn('/usr/local/bin/nyxid-machine-entrypoint',['--machine','--browser','--computer'],{env:{...process.env,NYXID_MACHINE_SEPARATION:'require-separated',NYXID_NODE_URL:`ws://127.0.0.1:${server.address().port}/api/v1/nodes/ws`},detached:true,stdio:['ignore','pipe','pipe']});
  for(const stream of [child.stdout,child.stderr])stream.on('data',bytes=>{output.push(bytes.toString());});
  await waitFor(()=>profile&&profile.runtime_id!==previousRuntime&&profile.saved_login_ready===true&&profile.browser_isolated===true&&profile.commands_isolated===true,label,45000);
 }
 // 1. Immediate clean SIGTERM must flush localStorage in both Secure and Dev browsers.
 for(const which of ['secure','dev']){
  const page=await call('browser',{browser:which,action:'navigate',url:browserUrl+'storage'},restartAuthority());
  assert.equal(page.status,'ok',`storage navigate ${which}: ${JSON.stringify(page)}`);
  assert.match(page.snapshot.text,/Queue day/);
  const btn=page.snapshot.elements.find(e=>e.label==='Switch to night');
  assert(btn,`storage button missing in ${which}`);
  const clicked=await call('browser',{browser:which,action:'click',ref:btn.ref},restartAuthority());
  assert.equal(clicked.status,'ok',`storage click ${which}: ${JSON.stringify(clicked)}`);
  assert.match(clicked.snapshot.text,/Queue night/);
 }
 const cleanStopAt=performance.now();
 const cleanExit=new Promise(resolve=>child.once('exit',(code,signal)=>resolve({code,signal})));
 process.kill(-child.pid,'SIGTERM');
 const exited=await Promise.race([cleanExit,delay(10000).then(()=>({timeout:true}))]);
 const cleanStopMs=performance.now()-cleanStopAt;
 assert(!exited.timeout,`clean SIGTERM stop exceeded 10s Docker stop budget`);
 assert.equal(exited.code,0,`clean SIGTERM must exit 0: ${JSON.stringify(exited)}`);
 await killContainerWorkers();
 await restartEntrypoint('clean stop restart');
 for(const which of ['secure','dev']){
  const persisted=await call('browser',{browser:which,action:'navigate',url:browserUrl+'storage'},restartAuthority());
  assert.equal(persisted.status,'ok',`post-clean-stop ${which}: ${JSON.stringify(persisted)}`);
  assert.match(persisted.snapshot.text,/Queue night/,`${which} browser must persist localStorage across immediate clean stop`);
 }
 // 2. Unclean SIGKILL leaves Xvfb locks, D-Bus/AT-SPI state and Singleton* symlinks;
 //    entrypoint must clean them and recover deterministically even on PID collision.
 try{process.kill(-child.pid,'SIGKILL');}catch{}
 await killContainerWorkers();
 assert(await fs.access('/tmp/.X99-lock').then(()=>true,()=>false),'unclean kill leaves /tmp/.X99-lock');
 assert(await fs.access('/tmp/.X100-lock').then(()=>true,()=>false),'unclean kill leaves /tmp/.X100-lock');
 // Simulate PID collision with an alive process (PID 1) in both Xvfb lock files.
 for(const lock of ['/tmp/.X99-lock','/tmp/.X100-lock']){
  await fs.chmod(lock,0o644);
  await fs.writeFile(lock,`${String(process.pid).padStart(10,' ')}\n`);
 }
 await restartEntrypoint('unclean kill restart');
 const afterKillExec=await call('exec',{job_id:randomUUID(),command:'true',services:[]},restartAuthority());
 assert.equal(afterKillExec.exit_code,0,`exec after unclean kill: ${JSON.stringify(afterKillExec)}`);
 const afterKillBrowser=await call('browser',{browser:'secure',action:'navigate',url:browserUrl+'storage'},restartAuthority());
 assert.equal(afterKillBrowser.status,'ok',`browser after unclean kill: ${JSON.stringify(afterKillBrowser)}`);
 assert.match(afterKillBrowser.snapshot.text,/Queue night/);
 const restartMs=performance.now()-restartStarted;
 console.log(`Clean stop (${cleanStopMs.toFixed(0)} ms) localStorage flush and unclean kill/start recovery passed in ${restartMs.toFixed(0)} ms`);
 for(const line of output.join('').split('\n').filter(line=>line.includes('secure_browser_startup')))console.log(line);
 for(const secret of [token,auth,signing.toString('hex')])assert(!output.join('').includes(secret),'node logs must not contain credentials');
 assert(!output.join('').includes('stderr-secret-fixture'),'developer diagnostics must never expose child stderr');
 console.log('| Scenario | Changed frames/s | Frame bytes/s | Actions |\n|---|---:|---:|---:|');
 for(const sample of performanceSamples)console.log(`| ${sample.scenario} | ${sample.fps.toFixed(2)} | ${sample.bytes_per_second.toFixed(0)} | ${sample.actions} |`);
 console.log(JSON.stringify({passed:true,capabilities:profile,desktop_frames:frames.length,file_round_trip_mib:4,file_round_trip_ms:transferMs,takeover_ms:takeoverMs,renderer_sandbox:true,agent_no_new_privs:true,agent_namespace_filter:true,desktop_performance:performanceSamples,input_to_frame_ms:{p50:latencies[4],p95:latencies[9]}}));
} catch(error){
 console.error(error.message);
 console.error('Node diagnostics:',output.join('').slice(-15000).replaceAll(token,'[redacted]').replaceAll(auth,'[redacted]').replaceAll(signing.toString('hex'),'[redacted]'));
 if(profile)console.error('Capability status:',JSON.stringify(profile));
 process.exitCode=1;
}finally{
 await Promise.all(screenshotWrites);
 clearInterval(heartbeat);if(child?.pid){try{process.kill(-child.pid,'SIGTERM');}catch{}}
 for(const c of wss.clients)c.terminate();wss.close();server.close();website?.close();browserSite?.close();
 await delay(300);if(child?.pid){try{process.kill(-child.pid,'SIGKILL');}catch{}}
 await killContainerWorkers().catch(()=>{});
 child?.stdout?.destroy();child?.stderr?.destroy();
}
