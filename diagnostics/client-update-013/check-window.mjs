// Ephemeral Windows runner only. Drives the real shipped updater UI.
import assert from 'node:assert/strict';
import {existsSync, readFileSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
const [port, mode, directory, expected] = process.argv.slice(2);
assert.equal(process.env.GITHUB_ACTIONS, 'true');
assert.equal(process.platform, 'win32');
assert.ok(['prepare', 'update', 'recovery', 'verify', 'tools', 'shadow'].includes(mode));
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
 if (mode === 'tools' || mode === 'shadow') {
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
   assert.equal(recognized, '0.1.16');
  }
  let ready=false;
  for(let i=0;i<90;i++){
   ready=await evaluate(`Array.from(document.querySelectorAll('button')).some(b=>${JSON.stringify(labels)}.includes(b.textContent.trim())&&!b.disabled)`);
   if(ready)break;await delay(1000);
  }
  assert.ok(ready,'Real update dialog did not offer installation');
  const before=await call('Page.captureScreenshot',{format:'png'});writeFileSync(join(directory,'updater-before.png'),Buffer.from(before.data,'base64'));
  if (process.env.OSIR_BASELINE_PREFLIGHT === '1') {
   writeFileSync(join(directory,'baseline-preflight.json'),JSON.stringify({passed:true,version,mode,updateButtonVisible:true,installedCandidate:false},null,2));
  } else {
   const clicked=await evaluate(`(()=>{const b=Array.from(document.querySelectorAll('button')).find(b=>${JSON.stringify(labels)}.includes(b.textContent.trim())&&!b.disabled);if(!b)return null;b.click();return b.textContent.trim();})()`);assert.ok(labels.includes(clicked));
   writeFileSync(join(directory,'updater-click.json'),JSON.stringify({passed:true,version,realUiButton:clicked,time:new Date().toISOString()},null,2));
   await delay(1000);
  }
 }else{
  const state=await evaluate(`({ready:!!document.querySelector('.osir-welcome-login'),text:!document.querySelector('#root [role=alertdialog]')})`);
  assert.equal(state.ready,true);assert.equal(state.text,true);
  const screenshot=await call('Page.captureScreenshot',{format:'png'});writeFileSync(join(directory,`updater-${mode}.png`),Buffer.from(screenshot.data,'base64'));
  writeFileSync(join(directory,`updater-${mode}.json`),JSON.stringify({passed:true,version,distribution,realRendererAndIpc:true},null,2));
 }
}finally{socket?.close();}
