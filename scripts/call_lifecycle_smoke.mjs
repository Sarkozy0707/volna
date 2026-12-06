/**
 * Deterministic real-media-panel join lifecycle regression.
 * No application/source monkeypatches, mocked JSON, devices or generated media.
 * Uses one owned app profile (--auto-network off --no-mdns), one fresh headless
 * Edge profile, and loopback CDP. Intercepts the genuine join POST and one genuine
 * state response to replay an old call:null after join has been acknowledged.
 * Exit0 = invariant holds; exit1 = FAIL (see result.failureKind).
 * No installs, persistent browser settings, account action, deletion or remote API.
 */
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {createHash,randomUUID} from 'node:crypto';
import {access,mkdir,readFile,writeFile} from 'node:fs/promises';
import {createInterface} from 'node:readline';
import path from 'node:path';
import {fileURLToPath} from 'node:url';

const opts=Object.create(null);
for(let i=2;i<process.argv.length;i+=2){
  if(!['--exe','--edge','--project-root'].includes(process.argv[i])||!process.argv[i+1]) throw new Error('Expected --exe PATH [--edge PATH] [--project-root PATH]');
  opts[process.argv[i]]=process.argv[i+1];
}
if(!opts['--exe']) throw new Error('--exe is required');
const root=path.resolve(opts['--project-root']??path.join(path.dirname(fileURLToPath(import.meta.url)),'..'));
const exe=path.resolve(opts['--exe']);
const edgeExe=path.resolve(opts['--edge']??'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe');
await Promise.all([access(exe),access(edgeExe)]);
const digest=bytes=>createHash('sha256').update(bytes).digest('hex').toUpperCase();
const beforeSha=digest(await readFile(exe));
const artifactRoot=path.join(root,'artifacts','call-lifecycle-'+randomUUID());
await mkdir(artifactRoot,{recursive:true});
const secrets=new Set();
const sleep=ms=>new Promise(resolve=>setTimeout(resolve,ms));
const metrics={captureStarted:false,timeline:[]};
let phase='start',app,edge,cdp,page,auth,lease='',joinRequest,staleResponse;
let arm=false,releasedJoin=false,releasedState=false,interceptError;
const mark=event=>metrics.timeline.push({event,elapsedMs:Date.now()-started});
const started=Date.now();
function safeError(error){
  let message=String(error?.message??error);
  for(const secret of secrets)if(secret)message=message.split(secret).join('<redacted>');
  return message.replace(/http:\/\/127\.0\.0\.1:\d+\/[^\s"']*/g,'<loopback-url>').slice(0,2000);
}
async function eventually(label,callback,timeout=15000){
  const until=Date.now()+timeout;
  while(Date.now()<until){
    if(interceptError)throw interceptError;
    const value=await callback();if(value)return value;
    await sleep(50);
  }
  throw new Error('Timed out: '+label);
}
class OwnedApp{
  constructor(){
    this.state=null;this.exited=false;this.code=null;
    const env={...process.env};delete env.VOLNA_TRACE;
    this.child=spawn(exe,['--headless','--script','--auto-network','off','--no-mdns','--data-dir',path.join(artifactRoot,'app-profile')],{windowsHide:true,stdio:['pipe','pipe','pipe'],env});
    this.closed=new Promise(resolve=>this.child.once('close',(code,signal)=>{this.exited=true;this.code=code??signal;resolve();}));
    this.child.once('error',()=>{this.exited=true;});
    this.child.stderr.on('data',()=>{});
    this.child.stdin.on('error',()=>{});
    createInterface({input:this.child.stdout}).on('line',line=>{
      if(line.length>4*1024*1024)return;
      let event;try{event=JSON.parse(line);}catch{return;}
      if(event.event!=='state')return;
      this.state=event;
      if(event.media_url)secrets.add(event.media_url);
      for(const room of event.rooms??[])if(room.invite)secrets.add(room.invite);
    });
  }
  send(op,values={}){
    assert(['create','refresh','quit'].includes(op));
    assert(!this.exited,'Owned app already exited');
    this.child.stdin.write(JSON.stringify({op,...values})+'\n');
  }
  async stop(){
    if(!this.exited){
      this.send('quit');
      await Promise.race([this.closed,sleep(6000)]);
      if(!this.exited){this.child.kill();await Promise.race([this.closed,sleep(3000)]);}
    }
  }
}
class CDP{
  constructor(socket){
    this.socket=socket;this.id=0;this.pending=new Map();this.listeners=new Map();this.exceptions=0;
    socket.addEventListener('message',event=>{
      let value;try{value=JSON.parse(String(event.data));}catch{return;}
      if(value.method==='Runtime.exceptionThrown')this.exceptions++;
      if(value.method){
        for(const fn of this.listeners.get(value.method)??[])Promise.resolve().then(()=>fn(value.params,value.sessionId)).catch(error=>{interceptError=error;});
      }
      const pending=this.pending.get(value.id);if(!pending)return;
      this.pending.delete(value.id);clearTimeout(pending.timer);
      value.error?pending.reject(new Error('CDP '+pending.method+' error '+value.error.code)):pending.resolve(value.result);
    });
    socket.addEventListener('close',()=>{for(const pending of this.pending.values()){clearTimeout(pending.timer);pending.reject(new Error('Owned CDP closed'));}this.pending.clear();});
  }
  static async connect(url){
    const socket=new WebSocket(url);
    await new Promise((resolve,reject)=>{socket.addEventListener('open',resolve,{once:true});socket.addEventListener('error',()=>reject(new Error('Owned CDP connection failed')),{once:true});});
    return new CDP(socket);
  }
  on(method,fn){if(!this.listeners.has(method))this.listeners.set(method,[]);this.listeners.get(method).push(fn);}
  send(method,params={},sessionId){
    const id=++this.id;
    return new Promise((resolve,reject)=>{
      const timer=setTimeout(()=>{this.pending.delete(id);reject(new Error('CDP timeout: '+method));},20000);
      this.pending.set(id,{method,timer,resolve,reject});
      this.socket.send(JSON.stringify({id,method,params,...(sessionId?{sessionId}:{})}));
    });
  }
  async evaluate(expression,awaitPromise=true){
    const reply=await this.send('Runtime.evaluate',{expression,awaitPromise,returnByValue:true},page);
    if(reply.exceptionDetails)throw new Error('Page evaluation failed: '+safeError(reply.result?.description??reply.exceptionDetails.text));
    return reply.result?.value;
  }
}
async function startEdge(){
  const profile=path.join(artifactRoot,'edge-profile');await mkdir(profile);
  edge=spawn(edgeExe,['--headless=new','--remote-debugging-port=0','--user-data-dir='+profile,
    '--no-first-run','--no-default-browser-check','--disable-background-networking','--disable-component-update',
    '--disable-sync','--disable-domain-reliability','--metrics-recording-only','--mute-audio','about:blank'],
    {windowsHide:true,stdio:['ignore','ignore','pipe']});
  let browserError='';
  edge.stderr.on('data',bytes=>{browserError=(browserError+String(bytes)).slice(-3000);});
  edge.once('error',error=>{browserError=String(error?.message??error);});
  const endpoint=await eventually('owned Edge CDP',async()=>{
    try{
      const lines=(await readFile(path.join(profile,'DevToolsActivePort'),'utf8')).trim().split(/\r?\n/);
      if(/^\d+$/.test(lines[0])&&lines[1]?.startsWith('/devtools/browser/'))return 'ws://127.0.0.1:'+lines[0]+lines[1];
    }catch{}
    // Edge's Windows launcher may exit0 before its owned browser child writes
    // DevToolsActivePort. The UUID profile remains the binding, not launcher life.
    if(edge.exitCode!==null&&edge.exitCode!==0)throw new Error('Owned Edge exited before CDP: '+edge.exitCode+' '+safeError(browserError));
    return null;
  },20000);
  cdp=await CDP.connect(endpoint);
}
function header(headers,name){return Object.entries(headers??{}).find(([key])=>key.toLowerCase()===name.toLowerCase())?.[1]??'';}
async function apiState(){
  const response=await fetch(auth.origin+'/api/state',{headers:{Authorization:'Bearer '+auth.token,'X-Volna-Client':lease},signal:AbortSignal.timeout(4000)});
  assert.equal(response.status,200,'Direct local observer requires the real lease');
  return response.json();
}
async function snapshot(){return cdp.evaluate('window.volnaTest.snapshot()');}
function brief(state){return {callActive:Boolean(state.call),sessionHash:state.call?.session?digest(state.call.session):null,tracks:state.localTracks?.length??null};}
async function intercepted(event,session){
  if(session!==page)return;
  const url=new URL(event.request.url);
  if(url.origin!==auth.origin){
    await cdp.send('Fetch.failRequest',{requestId:event.requestId,errorReason:'BlockedByClient'},page);return;
  }
  const isResponse=Number.isInteger(event.responseStatusCode);
  if(!isResponse&&url.pathname==='/api/command'&&event.request.method==='POST'){
    let data;try{data=JSON.parse(event.request.postData??'{}');}catch{}
    if(arm&&!joinRequest&&data?.op==='join'){
      lease=header(event.request.headers,'X-Volna-Client');
      assert(lease,'Join request must carry its real panel lease');
      joinRequest={id:event.requestId};
      mark('join-post-paused');return;
    }
  }
  if(isResponse&&url.pathname==='/api/state'&&arm&&joinRequest&&!releasedJoin&&!staleResponse){
    assert.equal(event.responseStatusCode,200,'Held state must be a successful real API response');
    const captured=await cdp.send('Fetch.getResponseBody',{requestId:event.requestId},page);
    const bytes=Buffer.from(captured.body,captured.base64Encoded?'base64':'utf8');
    const state=JSON.parse(bytes.toString('utf8'));
    assert.equal(state.call,null,'Held response must genuinely precede backend join');
    staleResponse={id:event.requestId,bytes,headers:event.responseHeaders??[],code:event.responseStatusCode};
    metrics.stale={callNull:true,bodySha256:digest(bytes),bodyBytes:bytes.length};
    mark('post-generation-state-call-null-held');return;
  }
  await cdp.send('Fetch.continueRequest',{requestId:event.requestId},page);
}
async function main(){
  phase='launch';app=new OwnedApp();
  await eventually('fresh local app state',()=>{
    if(app.exited)throw new Error('Owned app exited');
    return app.state?.media_url&&app.state.network?.auto_mode==='off'&&app.state.network?.auto_enabled===false;
  },20000);
  assert.equal(app.state.network.auto_endpoint,'','Automatic external endpoint must be disabled');
  app.send('create',{name:'Call lifecycle regression'});
  const room=await eventually('fresh voice channel',()=>app.state.rooms?.find(room=>room.channels?.some(channel=>channel.kind==='Voice')));
  const voice=room.channels.find(channel=>channel.kind==='Voice');
  const mediaUrl=new URL(app.state.media_url);
  assert.equal(mediaUrl.hostname,'127.0.0.1');
  const fragment=new URLSearchParams(mediaUrl.hash.slice(1));
  auth={origin:mediaUrl.origin,token:fragment.get('token')};
  assert(auth.token);secrets.add(auth.token);
  fragment.set('room',room.id);fragment.set('channel',voice.id);
  mediaUrl.searchParams.set('test','1');mediaUrl.hash=fragment.toString();secrets.add(mediaUrl.href);
  const served=await fetch(auth.origin+'/media.js',{headers:{Authorization:'Bearer '+auth.token},signal:AbortSignal.timeout(4000)});
  assert.equal(served.status,200);
  metrics.servedMediaJsSha256=digest(Buffer.from(await served.arrayBuffer()));
  await startEdge();
  const target=await cdp.send('Target.createTarget',{url:'about:blank'});
  ({sessionId:page}=await cdp.send('Target.attachToTarget',{targetId:target.targetId,flatten:true}));
  await cdp.send('Runtime.enable',{},page);await cdp.send('Page.enable',{},page);
  cdp.on('Fetch.requestPaused',intercepted);
  await cdp.send('Fetch.enable',{patterns:[{urlPattern:'*',requestStage:'Request'},{urlPattern:auth.origin+'/api/state*',requestStage:'Response'}]},page);
  await cdp.send('Page.navigate',{url:mediaUrl.href},page);
  await eventually('actual panel ready',()=>cdp.evaluate('Boolean(window.volnaTest&&window.volnaTest.ready)'));
  const ready=await snapshot();assert.equal(ready.call,null);assert.equal(ready.localTracks.length,0);
  assert.equal(await cdp.evaluate('location.hash'),'','Token fragment must be removed');
  mark('panel-ready-no-capture');
  phase='pause-join';arm=true;
  const joinPromise=cdp.evaluate('window.volnaTest.join('+JSON.stringify(room.id)+','+JSON.stringify(voice.id)+')');
  // Consume a possible early rejection without hiding it from the later await.
  joinPromise.catch(()=>{});
  await eventually('real join POST paused',()=>joinRequest);
  phase='hold-old-state';
  await eventually('timer state response while native join waits',()=>staleResponse,10000);
  assert.equal((await apiState()).call,null,'Native join has not run while POST is paused');
  phase='complete-join';releasedJoin=true;
  await cdp.send('Fetch.continueRequest',{requestId:joinRequest.id},page);
  const joined=await joinPromise;
  assert(joined.call?.session,'The actual join path must finish before stale response release');
  assert.equal(joined.localTracks.length,0,'No sources may start in this lifecycle test');
  const nativeJoined=await apiState();assert.equal(nativeJoined.call?.session,joined.call.session);
  metrics.beforeRelease={browser:brief(joined),backendActive:true,backendSameSession:true};
  mark('join-acknowledged-browser-and-backend');
  phase='release-stale-state';releasedState=true;
  // Replay exactly the captured genuine response body; no fabricated state JSON.
  await cdp.send('Fetch.fulfillRequest',{requestId:staleResponse.id,responseCode:staleResponse.code,
    responseHeaders:staleResponse.headers,body:staleResponse.bytes.toString('base64')},page);
  mark('genuine-old-state-released');
  await sleep(300);
  const after=await snapshot(),nativeAfter=await apiState();
  metrics.afterRelease={browser:brief(after),backendActive:Boolean(nativeAfter.call),backendSameSession:nativeAfter.call?.session===joined.call.session};
  metrics.noTracks=after.localTracks.length===0;
  metrics.uncaughtExceptions=cdp.exceptions;
  phase='assert-joined-session-survives';
  assert.equal(after.call?.session,joined.call.session,'Stale pre-join state response erased an acknowledged browser call');
  assert.equal(nativeAfter.call?.session,joined.call.session,'Native session unexpectedly changed');
  assert.equal(after.localTracks.length,0);assert.equal(cdp.exceptions,0);
  mark('invariant-held');
}
let result;
try{
  await main();
  result={status:'PASS',outcome:'JOIN_SESSION_PRESERVED'};
}catch(error){
  const reproduced=phase==='assert-joined-session-survives'&&metrics.beforeRelease?.browser.callActive
    &&metrics.afterRelease?.browser.callActive===false&&metrics.afterRelease?.backendSameSession===true;
  result={status:'FAIL',outcome:reproduced?'REGRESSION_REPRODUCED':'INFRASTRUCTURE_OR_PRECONDITION_FAILURE',
    failureKind:reproduced?'call-lifecycle-invariant':'test-infrastructure',phase,error:safeError(error)};
  process.exitCode=1;
}finally{
  // Resolve only interceptions owned by this page, then stop its session.
  if(cdp&&page){
    if(joinRequest&&!releasedJoin)try{await cdp.send('Fetch.continueRequest',{requestId:joinRequest.id},page);}catch{}
    if(staleResponse&&!releasedState)try{await cdp.send('Fetch.continueRequest',{requestId:staleResponse.id},page);}catch{}
    try{await cdp.send('Fetch.disable',{},page);}catch{}
    try{await cdp.evaluate('window.volnaTest?.leave()');}catch{}
    try{await cdp.send('Browser.close');}catch{}
  }
  if(edge&&edge.exitCode===null){
    await sleep(1000);
    if(edge.exitCode===null&&Number.isInteger(edge.pid)){
      const killer=spawn('taskkill.exe',['/PID',String(edge.pid),'/T','/F'],{windowsHide:true,stdio:'ignore'});
      await new Promise(resolve=>{killer.once('close',resolve);killer.once('error',resolve);});
    }
  }
  if(app)await app.stop();
  const afterSha=digest(await readFile(exe));
  if(afterSha!==beforeSha){result={...result,status:'FAIL',outcome:'BINARY_CHANGED',error:'Binary hash changed during owned test'};process.exitCode=1;}
  result={...result,taskId:'CALL-LIFECYCLE-TEST-20261206',agentRunId:'call-lifecycle-test-01',
    platform:'windows-x64',binarySha256Before:beforeSha,binarySha256After:afterSha,
    metrics,scope:'One fresh off/no-mdns headless app and owned Edge; genuine delayed API response; no capture or app code changes',
    notTested:['Physical devices','Public Internet/WAN/NAT','Media quality','Other lifecycle schedules']};
  await writeFile(path.join(artifactRoot,'result.json'),JSON.stringify(result,null,2));
  console.log(JSON.stringify({status:result.status,outcome:result.outcome,evidence:path.join(artifactRoot,'result.json')},null,2));
}
