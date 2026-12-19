// Ephemeral Windows runner only. Drives the real shipped updater UI.
import assert from 'node:assert/strict';
import {existsSync, readFileSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
const [port, mode, directory, expected] = process.argv.slice(2);
assert.equal(process.env.GITHUB_ACTIONS, 'true');
assert.equal(process.platform, 'win32');
assert.ok(['prepare', 'update', 'recovery', 'verify', 'tools', 'shadow', 'codex-install','codex-recheck'].includes(mode));
assert.match(port,/^\d+$/);
const delay=ms=>new Promise(r=>setTimeout(r,ms));
let socket, serial=0, pending=new Map();
async function connect(){
 const until=Date.now()+90000;
 while(Date.now()<until){
  try{
   const pages=await fetch(`http://127.0.0.1:${port}/json/list`).then(r=>r.json());
   const page=pages.find(p=>p.type==='page' && /^https?:\/\/tauri\.localhost\/(?:index.html)?$/.test(p.url));
   if(!page){await delay(500);continue;}
   const endpoint=new URL(page.webSocketDebuggerUrl); assert.equal(endpoint.hostname,'127.0.0.1');assert.equal(endpoint.port,port);
   socket=new WebSocket(endpoint);
   await new Promise((r,j)=>{socket.addEventListener('open',r,{once:true});socket.addEventListener('error',j,{once:true});});
   socket.addEventListener('message',({data})=>{const row=JSON.parse(String(data));if(row.id)pending.get(row.id)?.(row);});
   return;
  }catch{await delay(500);}
 }
 throw Error('Shipped application renderer did not become available');
}
function call(method,params={},timeout=15000){return new Promise((r,j)=>{const id=++serial;const timer=setTimeout(()=>{pending.delete(id);j(Error('CDP request timed out'));},timeout);pending.set(id,row=>{clearTimeout(timer);pending.delete(id);row.error?j(Error(row.error.message)):r(row.result);});socket.send(JSON.stringify({id,method,params}));});}
async function evaluate(expression, timeout){const row=await call('Runtime.evaluate',{expression,awaitPromise:true,returnByValue:true},timeout);assert.ok(!row.exceptionDetails,'Native IPC failed: '+String(row.exceptionDetails?.exception?.value??row.exceptionDetails?.exception?.description??row.exceptionDetails?.text??'').slice(0,240));return row.result?.value;}
try{
 await connect();
 let ready=false;
 for(let i=0;i<90;i++){
  ready = await evaluate(`!!window.__TAURI_INTERNALS__?.invoke && (${mode === 'recovery'
   ? "document.body?.innerText.includes('v31') && document.body.innerText.includes('v26')"
   : "!!document.querySelector('.osir-welcome-login')"})`);
  if(ready)break;await delay(1000);
 }
 assert.ok(ready, 'Expected main or database recovery screen did not render');
 const version=await evaluate(`window.__TAURI_INTERNALS__.invoke('plugin:app|version')`);assert.equal(version,expected);
 const distribution=await evaluate(`window.__TAURI_INTERNALS__.invoke('get_update_distribution')`);assert.equal(distribution.kind,'osir');assert.equal(distribution.updatesEnabled,true);
 if (mode === 'codex-install' || mode === 'codex-recheck') {
  const invoke = (command, args, milliseconds=90000) =>
   evaluate('window.__TAURI_INTERNALS__.invoke('+ JSON.stringify(command) +','+ JSON.stringify(args ?? {}) +')',milliseconds);
  const inspect = () => invoke('osir_codex_install_local',{action:'inspect'});
  const source='osir_mirror';
  const targetVersion='26.1212.4238.0';
  const targetBuild=targetVersion.split('.').reduce((v,n)=>v*65536+Number(n),0);
  assert.equal(Number.isSafeInteger(targetBuild),true);
  const evidence={source,targetVersion,targetBuild,mode};
  if (mode==='codex-install') {
   assert.equal((await inspect()).installedBuild,null);
   const current = (await invoke('osir_detect_tools')).find(t=>t.id==='codex');
   assert.equal(current?.status,'not_installed');
   async function inspectSource() {
   const check=await invoke('osir_codex_install_check',{source});
   assert.equal(check.installMethod,'windows_msix');
   assert.equal(check.source,source);
   assert.equal(check.actualSource,source);
   assert.equal(check.githubMirror,false);
   assert.equal(check.installedBuild,null);
   assert.equal(check.release.fullSize,776539121);
   assert.equal(check.release.version,targetVersion);
   assert.equal(check.release.build,targetBuild);
   assert.equal(check.release.updateAvailable,true);
   evidence.bytes=check.release.fullSize;
   console.log('Downloading verified x64 MSIX from the OSIR object mirror');
    return check;
   }
   const args = check => ({
     source,expectedBuild:check.release.build,targetPath:check.targetPath,
     expectedInstalledBuild:check.installedBuild,expectedSource:check.actualSource,
   });
   const prior=await inspectSource();
   console.log('Validate cancellation during an actual transfer on a clean target');
   const stopped=invoke('osir_codex_install_start',args(prior),35*60*1000).then(
     ()=>{throw new Error('Cancellation test completed an installation');},
     err=>{if(!String(err).includes('操作已取消'))throw err;return true;},
   );
   const deadline=Date.now()+180000;
   const cancelAtByte=async()=>{
    while(Date.now()<deadline){
     const state=await invoke('osir_codex_install_status');
     if(state?.phase==='downloading' && state.download?.received>0) {
       assert.equal(state.download.total,prior.release.fullSize);
       assert.equal(await invoke('osir_codex_install_cancel',{operationId:'stale'}),false);
       assert.equal(await invoke('osir_codex_install_cancel',{operationId:state.operationId}),true);
       return state;
     }
     await delay(125);
    }
    throw Error('No byte progress received');
   };
   const [cancelState]=await Promise.all([cancelAtByte(),stopped]);
   assert.equal((await invoke('osir_codex_install_status')).operationId,null);
   assert.equal((await inspect()).installedBuild,null);
   evidence.cancelledAt=cancelState.download.received;
   const check=await inspectSource();
   console.log('Retrying as a new operation');
   let lastBytes=0;
   let samples=0;
   const phases=new Set();
   let done=false;
   const install=invoke('osir_codex_install_start',args(check),35*60*1000).finally(()=>{done=true;});
   const monitor=async()=>{
    while(!done) {
     const state=await invoke('osir_codex_install_status');
     if(state?.phase==='downloading' && state.download) {
       assert.notEqual(state.operationId,cancelState.operationId);
       assert.equal(state.download.total,check.release.fullSize);
       assert.ok(state.download.received>=0 && state.download.received<=state.download.total);
       if(state.download.received>lastBytes) samples++;
       lastBytes=state.download.received;
     }
     if(state?.phase&&!phases.has(state.phase)){
      console.log('Observed stage:',state.phase);
      phases.add(state.phase);
     }
     await delay(600);
    }
   };
   const [report]=await Promise.all([install,monitor()]);
   assert.equal(report.installed,true);
   assert.equal(report.step,'completed');
   assert.equal(report.build,targetBuild);
   assert.ok(samples>0);
   assert.ok(phases.has('downloading'));
   evidence.samples=samples;
   evidence.phases=Array.from(phases);
  }
  const local=await inspect();
  assert.equal(local.installedBuild,targetBuild);
  const start=Date.now();
  const probes={};
  for(const cmd of ['osir_desktop_runtime','osir_detect_tools']){
   for(;;) {
    const record=(await invoke(cmd)).find(t=>t.id==='codex');
    if(record?.installed&&record.status==='installed'){
     assert.equal(record.kind,'desktop');
     assert.equal(record.version,targetVersion);
     assert.ok(!record.error);
     probes[cmd]={installed:record.installed,version:record.version,kind:record.kind,elapsedMs:Date.now()-start};
     break;
    }
    if(Date.now()-start>45000)throw Error('Codex registration missing from '+cmd);
    await delay(1500);
   }
  }
  writeFileSync(join(directory,mode+'.json'),JSON.stringify({...evidence,probes,passed:true},null,2));
 } else if (mode === 'tools' || mode === 'shadow') {
  const scenario = process.env.OSIR_TEST_NODE_CASE;
  assert.ok(['fresh', 'old-node', 'healthy-node'].includes(scenario));
  const evidence = join(directory, 'tool-versions.json');
  const tools = scenario === 'fresh' ? ['gemini', 'opencode', 'dsh', 'claude'] : ['gemini', 'claude'];
  const versions = () => evaluate(
    `window.__TAURI_INTERNALS__.invoke('get_tool_versions', {tools: ${JSON.stringify(tools)}, checkUpdates: false})`,
    90000,
  );
  if (mode === 'tools') {
   const previous = await versions();
   assert.equal(previous.length, tools.length);
   for (const name of tools) {
    const row = previous.find(item => item.name === name);
    assert.equal(row?.env_type, 'windows');
    if (scenario === 'old-node' && name === 'gemini') {
     assert.equal(row.installed_but_broken, true, 'Legacy Gemini must be detected as broken');
    } else {
     assert.equal(row.version, null, `Expected a clean ${name} installation`);
     assert.equal(row.installed_but_broken, false);
    }
    const action = scenario === 'old-node' && name === 'gemini' ? 'update' : 'install';
    process.stdout.write(`Running ${name} ${action} for ${scenario}\n`);
    await evaluate(
     `window.__TAURI_INTERNALS__.invoke('run_tool_lifecycle_action', {tools:[${JSON.stringify(name)}],action:${JSON.stringify(action)}})`,
     17 * 60 * 1000,
    );
   }
   const expectedGemini = scenario === 'healthy-node'
     ? process.env.OSIR_TEST_GEMINI_GLOBAL
     : process.env.OSIR_TEST_GEMINI_MANAGED;
   assert.ok(existsSync(expectedGemini), 'Expected Gemini entry was not installed');
   assert.ok(existsSync(process.env.OSIR_TEST_CLAUDE_NATIVE), 'Claude native entry was not installed');
  }
  const installed = await versions();
  const result = Object.fromEntries(tools.map(name => {
   const item = installed.find(row => row.name === name);
   assert.equal(item?.env_type, 'windows');
   assert.equal(item.installed_but_broken, false);
   assert.equal(item.error, null);
   assert.match(item.version, /^\d+\.\d+\.\d+/);
   return [name, item.version];
  }));
  if (mode === 'shadow') assert.deepEqual(result, JSON.parse(readFileSync(evidence, 'utf8')));
  writeFileSync(mode === 'tools' ? evidence : join(directory, 'tool-shadow-versions.json'), JSON.stringify(result, null, 2));
 } else if (mode === 'update' || mode === 'recovery') {
  const labels = mode === 'recovery' ? ['升级应用', 'Upgrade app'] : ['更新并重启', 'Update and restart'];
  if (mode === 'recovery') {
   const recognized = await evaluate(`window.__TAURI_INTERNALS__.invoke('check_app_update_available')`);
   assert.equal(recognized, '0.1.18');
  }
  // A mounted button may be invisible or covered during the dialog transition.
  const inspectTarget=()=>evaluate(`(()=>{
    const b=Array.from(document.querySelectorAll('button')).find(el=>
      ${JSON.stringify(labels)}.includes(el.textContent.trim()) && !el.disabled);
    if(!b) return null;
    for(let n=b;n;n=n.parentElement){
      const style=getComputedStyle(n);
      if(style.visibility!=='visible'||style.display==='none'||Number(style.opacity)<0.99) return null;
    }
    const r=b.getBoundingClientRect();
    const x=Math.floor(r.left+r.width/2),y=Math.floor(r.top+r.height/2);
    if(r.width<4||r.height<4||r.top<0||r.left<0||r.right>innerWidth||r.bottom>innerHeight) return null;
    if(!b.contains(document.elementFromPoint(x,y)))return null;
    return {x,y,label:b.textContent.trim(),width:innerWidth,height:innerHeight};
  })()`);
  let target;
  const deadline=Date.now()+90000;
  while(Date.now()<deadline){
    const current=await inspectTarget();
    if(current && JSON.stringify(current)===JSON.stringify(target)) break;
    target=current;
    await delay(350);
  }
  assert.ok(target && Date.now()<deadline,'No stable, visible, unobstructed update action');
  assert.deepEqual(await inspectTarget(),target);
  const before=await call('Page.captureScreenshot',{format:'png'});writeFileSync(join(directory,'updater-before.png'),Buffer.from(before.data,'base64'));
  if (process.env.OSIR_BASELINE_PREFLIGHT === '1') {
   writeFileSync(join(directory,'baseline-preflight.json'),JSON.stringify({passed:true,version,mode,updateButtonVisible:true,installedCandidate:false},null,2));
  } else {
   const {x,y,label}=target;
   await call('Input.dispatchMouseEvent',{type:'mouseMoved',x,y});
   assert.deepEqual(await inspectTarget(),target);
   await call('Input.dispatchMouseEvent',{type:'mousePressed',x,y,button:'left',buttons:1,clickCount:1});
   await call('Input.dispatchMouseEvent',{type:'mouseReleased',x,y,button:'left',buttons:0,clickCount:1});
   const click={passed:true,version,realUiButton:label,hitTested:true,pointer:target,time:new Date().toISOString()};
   writeFileSync(join(directory,'updater-click.json'),JSON.stringify(click,null,2));
   await delay(1000);
  }
 }else{
  const state=await evaluate(`({ready:!!document.querySelector('.osir-welcome-login'),text:!document.querySelector('#root [role=alertdialog]')})`);
  assert.equal(state.ready,true);assert.equal(state.text,true);
  const screenshot=await call('Page.captureScreenshot',{format:'png'});writeFileSync(join(directory,`updater-${mode}.png`),Buffer.from(screenshot.data,'base64'));
  writeFileSync(join(directory,`updater-${mode}.json`),JSON.stringify({passed:true,version,distribution,realRendererAndIpc:true},null,2));
 }
}finally{socket?.close();}
