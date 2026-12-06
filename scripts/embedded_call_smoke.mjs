/** Two owned Windows GUIs and embedded WebView2, normal Join/mic/camera paths.
 * Fresh profiles, loopback peers/CDP, external discovery disabled. Fake media
 * devices and muted output are supplied ONLY to these development processes.
 * Real screen capture is blocked; its UI path uses an owned generated canvas.
 * No physical media/device/picker/WAN claim.
 * No separate browser is launched. Owned processes only are closed at cleanup.
 */
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {createHash,randomUUID} from 'node:crypto';
import {mkdir,readFile,writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {createInterface} from 'node:readline';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
const root=path.resolve(path.dirname(fileURLToPath(import.meta.url)),'..');
const arg=process.argv.indexOf('--exe');assert(arg>0&&process.argv[arg+1],'--exe PATH required');
const exe=path.resolve(process.argv[arg+1]);
const digest=b=>createHash('sha256').update(b).digest('hex');
const exeSha=digest(await readFile(exe));
const harnessSha=digest(await readFile(fileURLToPath(import.meta.url)));
const out=path.join(root,'artifacts','embedded-call-'+randomUUID());await mkdir(out,{recursive:true});
const sleep=ms=>new Promise(r=>setTimeout(r,ms));
const seeds=[],guis=[],metrics={fakeMedia:true,physicalMedia:false,externalBrowser:false,screenCaptureBlocked:true};
const secrets=new Set();let phase='seed',error,status='FAIL';
async function eventually(label,fn,ms=25000){const end=Date.now()+ms;while(Date.now()<end){const v=await fn();if(v)return v;await sleep(100);}throw Error('Timed out: '+label);}
async function freePort(){const server=createServer();await new Promise((r,j)=>{server.once('error',j);server.listen(0,'127.0.0.1',r);});const port=server.address().port;await new Promise(r=>server.close(r));return port;}
function safe(e){let s=String(e?.message??e);for(const v of secrets)s=s.split(v).join('<redacted>');return s.replace(/http:\/\/127\.0\.0\.1:\d+\/[^\s"']*/g,'<loopback-url>').slice(0,2000);}
class Seed{
  constructor(name,port){this.profile=path.join(out,name);this.port=port;this.exited=false;const env={...process.env};for(const key of Object.keys(env))if(/^WEBVIEW2_/i.test(key)||key.toUpperCase()==='VOLNA_TRACE')delete env[key];
    this.child=spawn(exe,['--headless','--script','--auto-network','off','--no-mdns','--port',String(port),'--data-dir',this.profile],{windowsHide:true,stdio:['pipe','pipe','pipe'],env});
    this.closed=new Promise(r=>this.child.once('close',code=>{this.exited=true;this.code=code;r();}));this.child.on('error',()=>{this.exited=true;});this.child.stderr.on('data',()=>{});this.child.stdin.on('error',()=>{});
    createInterface({input:this.child.stdout}).on('line',line=>{if(line.length>4*1024*1024)return;let v;try{v=JSON.parse(line);}catch{return;}if(v.event==='state'){this.state=v;if(v.media_url)secrets.add(v.media_url);for(const room of v.rooms??[])if(room.invite)secrets.add(room.invite);}});seeds.push(this);
  }
  send(op,data={}){this.child.stdin.write(JSON.stringify({op,...data})+'\n');}
  async stop(){if(!this.exited){this.send('quit');await Promise.race([this.closed,sleep(6000)]);if(!this.exited){this.child.kill();await Promise.race([this.closed,sleep(2000)]);}}assert(this.exited,'Owned seed did not exit');}
}
class CDP{
  constructor(ws){this.ws=ws;this.id=0;this.pending=new Map();this.exceptions=0;this.requests=[];this.apiResponses=0;this.held=[];
    ws.onmessage=e=>{const v=JSON.parse(String(e.data));if(v.method==='Runtime.exceptionThrown')this.exceptions++;
      if(v.method==='Network.requestWillBeSent'&&v.params.request.url.includes('/api/'))this.requests.push(v.params.request);
      if(v.method==='Network.responseReceived'&&v.params.response.url.includes('/api/'))this.apiResponses++;
      if(v.method==='Fetch.requestPaused')this.held.push(v.params.requestId);
      const p=this.pending.get(v.id);if(!p)return;this.pending.delete(v.id);clearTimeout(p.timer);v.error?p.reject(Error('CDP '+v.error.message)):p.resolve(v.result);};
    ws.onclose=()=>{for(const p of this.pending.values()){clearTimeout(p.timer);p.reject(Error('Owned CDP closed'));}this.pending.clear();};
  }
  static async connect(url){const ws=new WebSocket(url);await new Promise((r,j)=>{ws.addEventListener('open',r,{once:true});ws.addEventListener('error',j,{once:true});});return new CDP(ws);}
  send(method,params={}){const id=++this.id;return new Promise((resolve,reject)=>{const timer=setTimeout(()=>{this.pending.delete(id);reject(Error('CDP timeout '+method));},12000);this.pending.set(id,{resolve,reject,timer});this.ws.send(JSON.stringify({id,method,params}));});}
  async eval(expression){const v=await this.send('Runtime.evaluate',{expression,returnByValue:true,awaitPromise:true});if(v.exceptionDetails)throw Error('Page exception: '+safe(v.result?.description??v.exceptionDetails.text));return v.result.value;}
}
async function gui(seed,listenPort=seed.port){const debug=await freePort();const env={...process.env};for(const key of Object.keys(env))if(/^WEBVIEW2_/i.test(key)||key.toUpperCase()==='VOLNA_TRACE')delete env[key];
  env.WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=`--remote-debugging-address=127.0.0.1 --remote-debugging-port=${debug} --use-fake-device-for-media-stream --use-fake-ui-for-media-stream --mute-audio`;
  const child=spawn(exe,['--auto-network','off','--no-mdns','--open-voice','--port',String(listenPort),'--data-dir',seed.profile],{stdio:['ignore','ignore','pipe'],env});
  const app={child,exited:false,profile:seed.profile};guis.push(app);app.closed=new Promise(r=>child.once('close',code=>{app.exited=true;app.code=code;r();}));child.on('error',()=>{app.exited=true;});child.stderr.on('data',()=>{});
  const page=await eventually('owned embedded WebView2 page',async()=>{if(app.exited)throw Error('GUI exited '+app.code);try{const pages=await(await fetch(`http://127.0.0.1:${debug}/json/list`,{signal:AbortSignal.timeout(1000)})).json();return pages.find(v=>v.type==='page'&&v.url.startsWith('http://127.0.0.1:')&&v.webSocketDebuggerUrl);}catch{return null;}},40000);
  app.cdp=await CDP.connect(page.webSocketDebuggerUrl);await app.cdp.send('Runtime.enable');await app.cdp.send('Network.enable');
  await eventually('embedded panel ready',()=>app.cdp.eval(`document.documentElement?.dataset.host==='embedded' && !!document.querySelector('#join-button') && !document.querySelector('#join-button').disabled`));
  const surface=await app.cdp.eval(`({embedded:document.documentElement.dataset.host,theme:document.documentElement.dataset.theme,synthetic:typeof window.volnaTest!=='undefined',width:innerWidth,height:innerHeight})`);
  assert.equal(surface.synthetic,false,'Normal capture path, not synthetic test API');assert(surface.width>100&&surface.height>100);app.surface=surface;
  // Observe ordinary capture/RTC paths without synthesizing tracks. Explicitly
  // reject screen access even if a future UI change starts it unexpectedly.
  await app.cdp.eval(`(()=>{window.__mediaSmoke={pcs:[],streams:[],calls:[]}; const rtc=window.RTCPeerConnection;window.RTCPeerConnection=new Proxy(rtc,{construct(t,args){const pc=Reflect.construct(t,args);__mediaSmoke.pcs.push(pc);return pc;}});const gum=navigator.mediaDevices.getUserMedia.bind(navigator.mediaDevices);navigator.mediaDevices.getUserMedia=async c=>{__mediaSmoke.calls.push({audio:!!c.audio,video:!!c.video});const stream=await gum(c);__mediaSmoke.streams.push(stream);return stream;};navigator.mediaDevices.getDisplayMedia=async()=>{throw new DOMException('Screen capture blocked by this owned test','NotAllowedError');};return true;})()`);
  // Capture future application timer callbacks, without freezing the browser's
  // media-source clock. Only the scheduled callbacks are held during the fault;
  // normal getUserMedia/RTC/HTTP code and response bytes remain real.
  await app.cdp.eval(`(()=>{
    const st=window.setTimeout.bind(window),ct=window.clearTimeout.bind(window),si=window.setInterval.bind(window),ci=window.clearInterval.bind(window);
    const records=new Map();let sequence=0,paused=false;
    function arm(record){record.due=performance.now()+record.remaining;const invoke=()=>{if(!record.interval)records.delete(record.id);Reflect.apply(record.fn,window,record.args);};record.native=record.interval?si(invoke,record.delay):st(invoke,record.remaining);}
    function schedule(interval,fn,delay,...args){if(typeof fn!=='function')throw new Error('String timers are outside this owned test');const record={id:--sequence,interval,fn,args,delay:Math.max(0,Number(delay)||0),remaining:Math.max(0,Number(delay)||0),native:null,due:0};records.set(record.id,record);if(!paused)arm(record);return record.id;}
    function clear(id){const r=records.get(id);if(r){records.delete(id);if(r.native!==null)(r.interval?ci:ct)(r.native);}else{ct(id);ci(id);}}
    window.setTimeout=(fn,delay,...args)=>schedule(false,fn,delay,...args);window.setInterval=(fn,delay,...args)=>schedule(true,fn,delay,...args);window.clearTimeout=clear;window.clearInterval=clear;
    window.__volnaTimerProbe={freeze(){paused=true;for(const r of records.values()){r.remaining=r.interval?r.delay:Math.max(0,r.due-performance.now());if(r.native!==null)(r.interval?ci:ct)(r.native);r.native=null;}return records.size;},resume(){paused=false;for(const r of records.values())arm(r);return records.size;}};
    return true;
  })()`);
  return app;
}
async function stats(app){return app.cdp.eval(`(async()=>{
  let audio=0,video=0,frames=0;const candidates=[],pairs=[],videos=[];
  const classify=address=>!address?'hidden':address.endsWith('.local')?'mdns':address.startsWith('127.')||address==='::1'?'loopback':address.includes(':')?'ipv6':'ipv4';
  for(const pc of __mediaSmoke.pcs){for(const s of (await pc.getStats()).values()){
    if(s.type==='inbound-rtp'&&!s.isRemote){if((s.kind||s.mediaType)==='audio')audio+=s.bytesReceived||0;if((s.kind||s.mediaType)==='video'){video+=s.bytesReceived||0;frames+=s.framesDecoded||0;videos.push({mid:s.mid,bytes:s.bytesReceived||0,frames:s.framesDecoded||0,connected:pc.connectionState==='connected'});}}
    if(s.type==='local-candidate'||s.type==='remote-candidate')candidates.push({side:s.type,protocol:s.protocol,type:s.candidateType,addressClass:classify(s.address||s.ip)});
    if(s.type==='candidate-pair')pairs.push({state:s.state,nominated:s.nominated,requestsSent:s.requestsSent,responsesReceived:s.responsesReceived,bytesSent:s.bytesSent,bytesReceived:s.bytesReceived});
  }}
  return {audio,video,frames,candidates,pairs,videos,connected:__mediaSmoke.pcs.filter(p=>p.connectionState==='connected').length,
    peerStates:__mediaSmoke.pcs.map(p=>({connection:p.connectionState,signaling:p.signalingState,ice:p.iceConnectionState,gathering:p.iceGatheringState,localType:p.localDescription?.type,remoteType:p.remoteDescription?.type,localCandidates:p.localDescription?.sdp.split('\\n').filter(l=>l.startsWith('a=candidate:')).length,remoteCandidates:p.remoteDescription?.sdp.split('\\n').filter(l=>l.startsWith('a=candidate:')).length})),
    tracks:__mediaSmoke.streams.flatMap(s=>s.getTracks().map(t=>({kind:t.kind,state:t.readyState}))),calls:__mediaSmoke.calls,hasNotice:Boolean(document.querySelector('#notice-text').textContent)};
})()`);}
async function apiAuth(app){const req=await eventually('actual panel command authority',()=>app.cdp.requests.find(v=>v.url.includes('/api/command')));const header=name=>Object.entries(req.headers).find(([k])=>k.toLowerCase()===name.toLowerCase())?.[1];const token=header('authorization'),client=header('x-volna-client');assert(token&&client);secrets.add(token);return {origin:new URL(req.url).origin,headers:{Authorization:token,'X-Volna-Client':client}};}
async function current(app){const a=app.auth;const response=await fetch(a.origin+'/api/state',{headers:a.headers,signal:AbortSignal.timeout(3000)});assert.equal(response.status,200,'Native owner must remain valid');return response.json();}
async function clickControl(app,id){
  assert(['join-button','camera-button','screen-button','leave-button'].includes(id));
  const point=await app.cdp.eval(`(()=>{const e=document.getElementById(${JSON.stringify(id)});const r=e.getBoundingClientRect();return {x:r.x+r.width/2,y:r.y+r.height/2,visible:!e.disabled&&r.width>0&&r.height>0&&r.x+r.width/2>=0&&r.y+r.height/2>=0&&r.x+r.width/2<innerWidth&&r.y+r.height/2<innerHeight};})()`);
  assert(point.visible,'Call control must be visible and enabled: '+id);
  await app.cdp.send('Input.dispatchMouseEvent',{type:'mousePressed',x:point.x,y:point.y,button:'left',clickCount:1});
  await app.cdp.send('Input.dispatchMouseEvent',{type:'mouseReleased',x:point.x,y:point.y,button:'left',clickCount:1});
}
async function helper(file,args){const child=spawn(file,args,{windowsHide:true,stdio:'ignore'});let exited=false;let code;const closed=new Promise((r,j)=>{child.once('error',j);child.once('close',v=>{exited=true;code=v;r();});});await Promise.race([closed,sleep(5000)]);if(!exited){child.kill();await Promise.race([closed,sleep(2000)]);}assert(exited,'Owned cleanup helper did not exit');assert.equal(code,0,'Owned cleanup helper failed');}
async function closeGui(app){if(app.exited)return;let issue;try{await helper('powershell',['-NoProfile','-Command',`$p = Get-Process -Id ${app.child.pid} -ErrorAction SilentlyContinue; if ($p) { $null = $p.CloseMainWindow() }`]);}catch(e){issue=e;}await Promise.race([app.closed,sleep(6000)]);if(!app.exited){try{await helper('taskkill',['/PID',String(app.child.pid),'/T','/F']);}catch(e){issue??=e;app.child.kill();}await Promise.race([app.closed,sleep(3000)]);}assert(app.exited,'Owned GUI did not exit');if(issue)throw issue;}
try{
  const a=new Seed('a',await freePort());const b=new Seed('b',await freePort());
  await eventually('seed listeners',()=>a.state?.addresses?.some(v=>v.startsWith('/ip4/127.0.0.1/tcp/'))&&b.state?.peer);
  a.send('nickname',{name:'Тест А'});b.send('nickname',{name:'Тест Б'});b.send('theme',{theme:'daylight'});
  a.send('create',{name:'Embedded call check'});const room=await eventually('seed community',()=>a.state.rooms?.find(v=>v.channels?.some(c=>c.kind==='Voice')));
  const addr=a.state.addresses.find(v=>v.startsWith(`/ip4/127.0.0.1/tcp/${a.port}/`));assert(addr);
  const invite=JSON.parse(Buffer.from(room.invite.split(':',2)[1],'base64url').toString('utf8'));invite.peers=[addr];
  const text='volna1:'+Buffer.from(JSON.stringify(invite)).toString('base64url');secrets.add(text);b.send('join',{invite:text});
  await eventually('second profile synchronized',()=>b.state.rooms?.some(v=>v.id===room.id&&v.channels?.some(c=>c.kind==='Voice')),35000);
  await Promise.all(seeds.map(v=>v.stop()));assert(seeds.every(v=>v.code===0));
  phase='native-host';const x=await gui(a),y=await gui(b,0);metrics.surfaces=[x.surface,y.surface];
  assert.equal(x.surface.theme,'signal');assert.equal(y.surface.theme,'daylight');
  for(const app of guis){assert.equal((await stats(app)).tracks.length,0,'Opening the room must not capture');await clickControl(app,'join-button');}
  for(const app of guis){app.auth=await apiAuth(app);}
  phase='audio';await eventually('normal fake-microphone audio received in both embedded views',async()=>{const values=await Promise.all(guis.map(stats));return values.every(s=>s.audio>1000&&s.connected>0&&s.tracks.some(t=>t.kind==='audio'&&t.state==='live'));},45000);
  await eventually('software audio playback starts without an autoplay bypass flag',async()=>{const v=await Promise.all(guis.map(app=>app.cdp.eval(`Array.from(document.querySelectorAll('audio')).some(a=>!a.paused&&!a.muted&&a.readyState>=2&&a.currentTime>0&&a.volume>0&&!a.error)`)));return v.every(Boolean);},10000);
  metrics.softwareAudioPlayback=true;
  metrics.audio=await Promise.all(guis.map(stats));for(const app of guis)await clickControl(app,'camera-button');
  phase='camera';await eventually('normal fake-camera video decoded in both views',async()=>{const v=await Promise.all(guis.map(stats));return v.every(s=>s.video>1000&&s.frames>2);},35000);
  metrics.video=await Promise.all(guis.map(stats));
  phase='generated-screen';
  for(const app of guis){
    // Replace only the test's deny stub: never call the actual desktop API.
    await app.cdp.eval(`(()=>{navigator.mediaDevices.getDisplayMedia=async()=>{const c=document.createElement('canvas');c.width=1280;c.height=720;const ctx=c.getContext('2d');let frame=0;const paint=()=>{ctx.fillStyle='#15382f';ctx.fillRect(0,0,c.width,c.height);ctx.fillStyle='#8de4c8';ctx.fillRect((frame++*17)%1100,180,180,200);ctx.font='36px sans-serif';ctx.fillText('Volna generated screen test',60,90);};paint();const stream=c.captureStream(15);const timer=setInterval(()=>{if(stream.getVideoTracks()[0].readyState!=="live"){clearInterval(timer);return;}paint();},67);stream.getVideoTracks()[0].addEventListener('ended',()=>clearInterval(timer),{once:true});__mediaSmoke.streams.push(stream);return stream;};return true;})()`);
    await eventually('screen control ready',()=>app.cdp.eval(`!document.querySelector('#screen-button').disabled`));
    await clickControl(app,'screen-button');
  }
  await eventually('camera and generated screen independently decoded on distinct mids',async()=>(await Promise.all(guis.map(stats))).every(v=>new Set(v.videos.filter(s=>s.connected&&s.bytes>1000&&s.frames>2&&typeof s.mid==='string'&&s.mid.length).map(s=>s.mid)).size>=2),35000);
  metrics.syntheticScreenSource=true;metrics.screen=await Promise.all(guis.map(stats));
  for(const app of guis)await clickControl(app,'screen-button');
  await eventually('stopping generated screen preserves live microphone and camera',async()=>(await Promise.all(guis.map(stats))).every(s=>s.tracks.length===3&&s.tracks[0].state==='live'&&s.tracks[1].state==='live'&&s.tracks[2].state==='ended'&&s.connected>0));
  const before=await Promise.all(guis.map(current));assert(before.every(v=>v.call?.session&&v.participants.length===1));
  const sessionHashes=before.map(v=>digest(v.call.session));
  phase='renderer-timer-pause';metrics.frozenApplicationTimers=[];
  for(const app of guis){await app.cdp.send('Fetch.enable',{patterns:[{urlPattern:app.auth.origin+'/api/*',requestStage:'Request'}]});metrics.frozenApplicationTimers.push(await app.cdp.eval(`__volnaTimerProbe.freeze()`));}
  assert(metrics.frozenApplicationTimers.every(n=>n>0));
  // Drain previous in-flight server requests (control timeout <=3s). All new
  // renderer API requests are held before dispatch; long-poll cannot renew TTL.
  await sleep(3500);const responseCounts=guis.map(app=>app.cdp.apiResponses);
  await sleep(18000);
  assert(guis.every((app,i)=>app.cdp.apiResponses===responseCounts[i]),'No renderer API response/renewal may reach bridge during the measured pause');
  const after=await Promise.all(guis.map(current));assert.deepEqual(after.map(v=>digest(v.call?.session??'')),sessionHashes);assert(after.every(v=>v.participants.length===1));
  metrics.carrierProgressDuringPause=after.map((v,i)=>({received:v.network.tunnel_received_bytes-before[i].network.tunnel_received_bytes,sent:v.network.tunnel_sent_bytes-before[i].network.tunnel_sent_bytes}));
  // A quiet voice call can use Opus DTX. Require live authenticated traffic,
  // then also prove fresh decoded media progress after callbacks resume.
  assert(metrics.carrierProgressDuringPause.every(v=>v.received>0&&v.sent>0),'Authenticated native carrier must remain active while renderer API is held');
  metrics.heldRendererRequests=guis.map(app=>app.cdp.held.length);assert(metrics.heldRendererRequests.every(v=>v>0));metrics.rendererResponsesDuringMeasuredPause=guis.map((app,i)=>app.cdp.apiResponses-responseCounts[i]);
  for(const app of guis){for(const requestId of app.cdp.held.splice(0))await app.cdp.send('Fetch.continueRequest',{requestId});await app.cdp.send('Fetch.disable');await app.cdp.eval(`__volnaTimerProbe.resume()`);}
  metrics.nativeOwnerSurvivesRendererTimerPauseMs=18000;
  const resumed=await Promise.all(guis.map(stats));
  await eventually('fresh audio/video decoding recovers after application timers resume',async()=>{const v=await Promise.all(guis.map(stats));return v.every((s,i)=>s.connected>0&&s.audio>resumed[i].audio&&s.video>resumed[i].video&&s.frames>resumed[i].frames);},12000);
  metrics.afterPause=await Promise.all(guis.map(stats));
  assert.deepEqual((await Promise.all(guis.map(current))).map(v=>digest(v.call?.session??'')),sessionHashes,'Recovery must preserve the same call, not silently rejoin');
  phase='leave';for(const app of guis)await clickControl(app,'leave-button');
  await eventually('explicit leave releases every normal capture track',async()=>{const v=await Promise.all(guis.map(stats));return v.every(s=>s.tracks.length&&s.tracks.every(t=>t.state==='ended'));});
  await eventually('backend acknowledges explicit leave',async()=>(await Promise.all(guis.map(current))).every(v=>v.call===null),6000);
  metrics.exceptions=guis.map(v=>v.cdp.exceptions);assert(metrics.exceptions.every(v=>v===0));
  assert.equal(digest(await readFile(exe)),exeSha);status='PASS';
}catch(e){error=safe(e);metrics.failureObservations=[];for(const app of guis){try{metrics.failureObservations.push({surface:app.surface,stats:await stats(app),backend:app.auth?await current(app):null});}catch(observationError){metrics.failureObservations.push({error:safe(observationError)});}}}finally{
  const cleanup=[];for(const app of guis){try{await closeGui(app);cleanup.push({kind:'gui',exited:app.exited});}catch(e){status='FAIL';cleanup.push({kind:'gui',exited:app.exited,error:safe(e)});}finally{try{app.cdp?.ws.close();}catch{}}}
  for(const seed of seeds){try{await seed.stop();cleanup.push({kind:'seed',exited:seed.exited});}catch(e){status='FAIL';cleanup.push({kind:'seed',exited:seed.exited,error:safe(e)});}}
  metrics.cleanup=cleanup;
  const harnessAfter=digest(await readFile(fileURLToPath(import.meta.url)));if(harnessAfter!==harnessSha){status='FAIL';error='Harness changed during execution';}
  const exeAfter=digest(await readFile(exe));if(exeAfter!==exeSha){status='FAIL';error='Executable changed during execution';}
  const result={status,phase,error,exeSha256:exeSha,exeAfterSha256:exeAfter,harnessSha256:harnessSha,harnessAfterSha256:harnessAfter,metrics,limitations:['Synthetic browser devices only; physical microphone/camera/screen not tested','Single Windows host/loopback; no physical two-PC NAT/CGNAT assertion','Development-only CDP/fake-device flags not present in normal application launch']};
  let encoded=JSON.stringify(result,null,2);for(const value of secrets)if(value)encoded=encoded.split(value).join('<redacted>');await writeFile(path.join(out,'result.json'),encoded+'\n');console.log(JSON.stringify({status,phase,error,artifactRoot:out}));if(status!=='PASS')process.exitCode=1;
}
