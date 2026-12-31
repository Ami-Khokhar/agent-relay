'use strict';
const boardTitle = `<header class="board-title"><h1>Team Board</h1><svg class="relay-etching" viewBox="0 0 265 155" aria-hidden="true" focusable="false" fill="none"><defs><pattern id="paper-grid" width="12" height="12" patternUnits="userSpaceOnUse"><path d="M12 0H0V12" stroke="#a2aabd" stroke-opacity=".23" stroke-width=".65"/></pattern><linearGradient id="ink-fade" x1="5" y1="0" x2="255" y2="0" gradientUnits="userSpaceOnUse"><stop stop-color="#335e85" stop-opacity=".18"/><stop offset=".48" stop-color="#2b5579" stop-opacity=".72"/><stop offset="1" stop-color="#214769" stop-opacity=".9"/></linearGradient></defs><rect x="13" y="0" width="241" height="152" fill="url(#paper-grid)" opacity=".7"/><circle cx="173" cy="76" r="59" stroke="#8392aa" stroke-width=".7" opacity=".43"/><circle cx="173" cy="76" r="47" stroke="#8392aa" stroke-width=".7" opacity=".28"/><path d="M11 76h244M172 9v134" stroke="#70839b" stroke-dasharray="1 4" opacity=".36"/><g stroke="url(#ink-fade)" stroke-width="1.05" stroke-linecap="round"><path d="M18 129 C61 129 101 128 138 91 S190 32 251.0 19"/><path d="M19 118 C64 118 98 118 136 86 S195 36 249.3 32"/><path d="M23 107 C67 107 95 108 134 81 S200 40 247.6 45"/><path d="M23 96 C70 96 92 98 132 76 S205 44 245.9 58"/><path d="M28 85 C73 85 89 88 130 71 S210 48 244.2 71"/><path d="M31 74 C76 74 86 78 128 66 S215 52 242.5 84"/><path d="M33 63 C79 63 83 68 126 61 S220 56 240.8 97"/><path d="M36 52 C82 52 80 58 124 56 S225 60 239.1 110"/></g><path d="M14 119C86 119 94 94 137 77S201 34 252 34" stroke="#244d77" stroke-width="1.45"/><path class="handoff-pulse" d="M14 119C86 119 94 94 137 77S201 34 252 34" pathLength="250" stroke="#4f8e8a" stroke-width="3" stroke-linecap="round"/><circle cx="173" cy="61" r="4.4" fill="#f9f8f3" stroke="#244d77" stroke-width="1.2"/><circle cx="252" cy="34" r="2.5" fill="#244d77"/><circle cx="14" cy="119" r="2.2" fill="#244d77"/><path d="M228 129h11m-5.5-5.5v11" stroke="#7e8fa5" stroke-width=".8"/></svg></header>`;
const wave = `<figure class="wave-field"><svg class="bottom-wave" aria-hidden="true" focusable="false" viewBox="0 0 980 170" fill="none"><defs><linearGradient id="wave-ink" x1="0" y1="0" x2="980" y2="0" gradientUnits="userSpaceOnUse"><stop stop-color="#557b73" stop-opacity="0"/><stop offset=".24" stop-color="#557b73" stop-opacity=".49"/><stop offset=".72" stop-color="#648794" stop-opacity=".55"/><stop offset="1" stop-color="#648794" stop-opacity="0"/></linearGradient></defs><g id="wave-strokes" stroke="url(#wave-ink)" stroke-width=".8"></g></svg><button type="button" class="wave-control" aria-label="Pause background wave" title="Pause background wave"><svg viewBox="0 0 16 16" aria-hidden="true" fill="none"><path d="M6 4.5v7m4-7v7" stroke="currentColor" stroke-width="1.1" stroke-linecap="round"/></svg></button></figure>`;
const waveMedia=matchMedia('(prefers-reduced-motion: reduce)');
let waveRaf=0,waveTime=0,waveLast=null,wavePaint=0,wavePaused=false,wavePaths=[];
const smooth=t=>t*t*(3-2*t);
const mix=(a,b,t)=>a+(b-a)*t;
function sampleHash(x,y){
  let a=Math.imul(x+573,374761393)^Math.imul(y+295,668265263);
  a=Math.imul(a^(a>>>13),1274126177);return ((a^(a>>>16))>>>0)/4294967295*2-1;
}
function driftNoise(x,y){
  const ix=Math.floor(x),iy=Math.floor(y),u=smooth(x-ix),v=smooth(y-iy);
  return mix(mix(sampleHash(ix,iy),sampleHash(ix+1,iy),u),mix(sampleHash(ix,iy+1),sampleHash(ix+1,iy+1),u),v);
}
function drawWave(){
  const t=waveTime;
  wavePaths.forEach((path,i)=>{
    const v=(i-6)/6,pts=[];
    for(let j=0;j<=42;j++){
      const u=j/42,x=980*u;
      const envelope=.35+.65*Math.sin(Math.PI*u);
      const tide=14*Math.sin(u*7.2-t*.067)+8*Math.sin(u*12.4+t*.045+.9);
      const noise=23*driftNoise(u*2.7-t*.055+3.4,1.36+t*.047);
      const spread=1.02+.24*driftNoise(u*2.2+t*.042,3.8)+.15*Math.sin(u*6.7-t*.04);
      const y=85+envelope*(tide+noise)+v*39*spread+v*5*driftNoise(u*3.5+.2,t*.039+v*.17);
      pts.push([x,y]);
    }
    const f=n=>n.toFixed(1);
    let d='M'+f(pts[0][0])+' '+f(pts[0][1]);
    for(let j=1;j<pts.length-1;j++){const [x,y]=pts[j], [nx,ny]=pts[j+1];d+='Q'+f(x)+' '+f(y)+' '+f((x+nx)/2)+' '+f((y+ny)/2);}
    const last=pts.at(-1);d+='T'+f(last[0])+' '+f(last[1]);path.setAttribute('d',d);
  });
}
function waveTick(now){
  waveRaf=0;
  if(wavePaused||waveMedia.matches||document.hidden||!wavePaths.length){waveLast=null;return;}
  if(waveLast!==null)waveTime+=Math.min((now-waveLast)/1000,.09);
  waveLast=now;
  if(now-wavePaint>42){drawWave();wavePaint=now;}
  waveRaf=requestAnimationFrame(waveTick);
}
function refreshWave(){
  if(waveRaf)cancelAnimationFrame(waveRaf);
  waveRaf=0;waveLast=null;
  const ctrl=out.querySelector('.wave-control');
  if(ctrl){
    ctrl.hidden=waveMedia.matches;
    const label=wavePaused?'Resume background wave':'Pause background wave';
    ctrl.setAttribute('aria-label',label);ctrl.title=label;
    ctrl.querySelector('path').setAttribute('d',wavePaused?'M6 4.5L11 8 6 11.5Z':'M6 4.5v7m4-7v7');
  }
  if(wavePaths.length&&!wavePaused&&!waveMedia.matches&&!document.hidden)waveRaf=requestAnimationFrame(waveTick);
}
function syncWave(){
  const group=out.querySelector('#wave-strokes');
  wavePaths=[];
  if(group){
    for(let i=0;i<13;i++){
      const p=document.createElementNS('http://www.w3.org/2000/svg','path');
      p.setAttribute('opacity',i===6?'1':String(.62+.16*Math.cos((i-6)*.45)));
      group.append(p);wavePaths.push(p);
    }
    // Always draw once, including when the user has reduced motion enabled.
    drawWave();
    out.querySelector('.wave-control').addEventListener('click',()=>{wavePaused=!wavePaused;refreshWave();});
  }
  refreshWave();
}
waveMedia.addEventListener('change',refreshWave);
document.addEventListener('visibilitychange',()=>{refreshWave();if(document.hidden) stopTracePoll(); else if(page==='trace'&&session&&!tracePaused) readTrace({incremental:Boolean(traceLoad?.data)});});
addEventListener('online',()=>{if(page==='trace'&&session&&!tracePaused) readTrace({incremental:Boolean(traceLoad?.data)});});
addEventListener('offline',()=>{if(page==='trace'&&session){stopTracePoll();traceStatus='offline';if(traceLoad) traceLoad.error='Offline. Showing last snapshot.';render();}});

const views={board:'Team Board',trace:'Run Trace',threads:'Conversations',keys:'API Keys',door:'Cloud Doorway'};
const out=document.querySelector('#view'), dialog=document.querySelector('#keydialog'), nav=document.querySelector('#nav');
const origin=location.origin;
const loopback=location.protocol==='http:' && ['127.0.0.1','[::1]','localhost'].includes(location.hostname);
let page='board', session=null, snapshot=null, selectedTeam=null, selectedThread=null, selectedThreadTeam=null, selectedRun=null, selectedTask=null;
let loading=false, connectionError='', notice='', action=null, busy=false;
let threadLoad=null, threadGeneration=0, sessionGeneration=0;
let traceLoad=null, traceGeneration=0, selectedEvent=null, traceQuery='', composerError='';
const composerDrafts=new Map();
let tracePaused=false, traceStatus='idle', traceTimer=0;
const TRACE_POLL_MS=3000;
function clearThread(){threadLoad=null;threadGeneration++;}
function stopTracePoll(){if(traceTimer){clearTimeout(traceTimer);traceTimer=0;}}
function clearTrace(){stopTracePoll();traceLoad=null;traceGeneration++;selectedEvent=null;traceStatus='idle';}
const esc=value=>String(value).replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));
const btn=(label,id,kind='',extra='')=>'<button type="button" class="btn '+kind+'" data-act="'+id+'" '+extra+'>'+label+'</button>';
const state=(label,important=false)=>'<span class="state '+(important?'actionable':'')+'">'+esc(String(label).replaceAll('_',' '))+'</span>';
const text=(value)=>typeof value==='string'?value:'';
const title=name=>'<header class="pagehead"><h1>'+name+'</h1></header>';
const pairs=fields=>'<dl>'+fields.map(([key,value])=>'<dt>'+key+'</dt><dd>'+esc(value)+'</dd>').join('')+'</dl>';
const row=(label,status,body,important=false)=>'<details class="row"><summary><strong>'+esc(label)+'</strong><span class="end">'+state(status,important)+'<i class="chevron"></i></span></summary><div class="revealed">'+body+'</div></details>';
const line=kind=>'<p class="muted live-notice">'+kind+'</p>';
function shownDate(n){
  if(n===null) return 'No expiry recorded';
  if(!Number.isSafeInteger(n)) return 'Unknown expiry';
  const date=new Date(n*1000);
  return Number.isNaN(date.valueOf())?'Unknown expiry':date.toLocaleString();
}
function clearDialog(){
  if(dialog.open) dialog.close();
  // Clearing immediately prevents cancelled or revealed secrets remaining in the DOM.
  dialog.replaceChildren(); action=null;
}
function signedOut(){composerDrafts.clear();composerError='';
  sessionGeneration++;busy=false;loading=false;
  session=null; snapshot=null; selectedTeam=null; selectedThread=null; selectedThreadTeam=null; selectedRun=null; selectedTask=null; traceQuery=''; clearDialog();clearThread();clearTrace();
}
function publishNotice(s){
  notice=s; document.querySelector('#toast').textContent=s;
}
async function api(path,method='GET',payload){
  if(!loopback) throw new Error('not-loopback');
  const headers={'Accept':'application/json'};
  if(payload!==undefined) headers['Content-Type']='application/json';
  if(method!=='GET' && session) headers['X-Console-CSRF']=session;
  const res=await fetch(origin+'/api/console/v1/'+path,{
    method,headers,body:payload===undefined?undefined:JSON.stringify(payload),
    cache:'no-store',credentials:'same-origin',redirect:'error',mode:'same-origin',referrerPolicy:'same-origin',
    signal:AbortSignal.timeout(8000)
  });
  if(!res.ok) throw Object.assign(new Error('request-failed'),{status:res.status});
  if(res.status===204) return {};
  return res.json();
}
function parseSummary(data){
  if(!data || typeof data!=='object' || !data.capabilities || !['teamBoard','conversations','conversationText','keys','keysWrite','doorway','jobDeny','approval'].every(k=>typeof data.capabilities[k]==='boolean') || (data.capabilities.teamWrite!==undefined && typeof data.capabilities.teamWrite!=='boolean')
    || !['teams','conversations','keys','jobs','profiles'].every(k=>Array.isArray(data[k]))) throw new Error('bad-summary');
  // A shape error disables all mutations instead of displaying fabricated empty/current state.
  const has=(o,...fields)=>!!o && fields.every(f=>typeof o[f]==='string' && o[f].length>0);
  const projects=data.projects===undefined?[]:data.projects;
  if(!Array.isArray(projects)||!projects.every(p=>has(p,'id','name','path')&&(p.parentId===null||typeof p.parentId==='string')&&Array.isArray(p.pathIds)&&p.pathIds.every(x=>typeof x==='string')&&Array.isArray(p.participants)&&p.participants.every(x=>typeof x==='string')&&Array.isArray(p.teamIds)&&p.teamIds.every(x=>typeof x==='string')&&Array.isArray(p.sessionIds)&&p.sessionIds.every(x=>typeof x==='string'))) throw new Error('bad-summary');
  data.projects=projects;
  if(!data.teams.every(t=>has(t,'id','name','status')) ||
    !data.conversations.every(c=>has(c,'id','teamId','status')) ||
    (data.tasks!==undefined && (!Array.isArray(data.tasks) || !data.tasks.every(t=>has(t,'id','teamId','participant','status') && Number.isFinite(t.updatedAt) && Array.isArray(t.dependencies) && t.dependencies.every(d=>typeof d==='string')))) ||
    (data.questions!==undefined && (!Array.isArray(data.questions) || !data.questions.every(q=>has(q,'id','teamId') && (q.question===undefined || (data.capabilities.conversationText && typeof q.question==='string'))))) ||
    !data.keys.every(k=>has(k,'name') && has(k,'revision') && typeof k.active==='boolean' && Array.isArray(k.profiles) && k.profiles.length && k.profiles.every(p=>typeof p==='string') && (k.expiresAt===null || Number.isSafeInteger(k.expiresAt))) ||
    !data.jobs.every(j=>has(j,'id','profile','status','source') && ['local','inbox'].includes(j.source) && Number.isSafeInteger(j.expiresAt)) ||
    !data.profiles.every(p=>typeof p==='string')) throw new Error('bad-summary');
  if(data.release!==undefined && (!data.release || typeof data.release!=='object' || typeof data.release.currentVersion!=='string' || !Array.isArray(data.release.pending) ||
    !data.release.pending.every(p=>has(p,'identityDigest','version','tag','severity','category','state')))) throw new Error('bad-summary');
  return data;
}
const csrfOf=response=>{
  if(typeof response?.csrf!=='string' || !response.csrf) throw new Error('bad-session');
  return response.csrf;
};
async function refresh({quiet=false}={}){
  clearThread();
  const generation=sessionGeneration;
  loading=true;
  if(!quiet){connectionError=''; render();}
  try{
    const current=parseSummary(await api('summary'));
    if(generation!==sessionGeneration)return;
    snapshot=current; connectionError='';
  }catch(e){
    if(generation!==sessionGeneration)return;
    snapshot=null;
    if(e.status===401){signedOut(); connectionError='Session expired. Enter a new one-time launch code.';}
    else connectionError='Current Relay state could not be read. No changes are available until you reconnect.';
  } finally{if(generation===sessionGeneration){loading=false;render();}}
  if(!session && connectionError) render();
  if(session && snapshot && page==='trace') await readTrace();
}
function parseTrace(data){
  const named=value=>typeof value==='string' && value.length>0;
  if(!data || typeof data!=='object' || !named(data.runId) || !named(data.name) || !named(data.status) || data.source!=='team' || typeof data.truncated!=='boolean' || !Array.isArray(data.tasks) || !Array.isArray(data.events)) throw new Error('bad-trace');
  if(data.participants!==undefined && (!Array.isArray(data.participants) || !data.participants.every(named))) throw new Error('bad-trace');
  if(!data.tasks.every(t=>named(t.id)&&named(t.teamId)&&named(t.participant)&&named(t.status)&&Number.isFinite(t.updatedAt)&&Array.isArray(t.dependencies)&&t.dependencies.every(d=>typeof d==='string'))) throw new Error('bad-trace');
  if(!data.events.every(e=>named(e.id)&&Number.isSafeInteger(e.seq)&&named(e.kind)&&named(e.actor)&&e.source==='team'&&Number.isFinite(e.createdAt)&&(e.recipient===null||named(e.recipient))&&(e.threadId===null||named(e.threadId))&&(e.assignmentId===null||named(e.assignmentId))&&(e.visibility===undefined||e.visibility==='direct'||e.visibility==='team')&&e.body===undefined)) throw new Error('bad-trace');
  return data;
}
function mergeTrace(existing,incoming){
  const byId=new Map();
  for(const event of existing?.events||[]) byId.set(event.id,event);
  for(const event of incoming.events) byId.set(event.id,event);
  const events=[...byId.values()].sort((a,b)=>a.seq-b.seq||(a.id<b.id?-1:a.id>b.id?1:0));
  return {...incoming,truncated:Boolean(existing?.truncated||incoming.truncated),events};
}
function buildRunExport(traceData,exportedAt=new Date().toISOString()){
  return {
    schema:'agent-relay.console.run-trace.v1',
    exportedAt,
    run:{id:traceData.runId,name:traceData.name,status:traceData.status,source:traceData.source,truncated:Boolean(traceData.truncated)},
    tasks:traceData.tasks.filter(t=>t.teamId===traceData.runId).map(t=>({id:t.id,participant:t.participant,status:t.status,updatedAt:t.updatedAt,dependencies:t.dependencies.slice()})),
    events:traceData.events.map(e=>({id:e.id,seq:e.seq,kind:e.kind,actor:e.actor,recipient:e.recipient,threadId:e.threadId,assignmentId:e.assignmentId,createdAt:e.createdAt,source:e.source}))
  };
}
function downloadRunExport(traceData){
  const payload=JSON.stringify(buildRunExport(traceData),null,2);
  const safeId=String(traceData.runId).replace(/[^A-Za-z0-9_-]/g,'_').slice(0,64)||'run';
  const blob=new Blob([payload],{type:'application/json'});
  const url=URL.createObjectURL(blob);
  const a=document.createElement('a');
  a.href=url;a.download='agent-relay-trace-'+safeId+'.json';
  document.body.append(a);a.click();a.remove();
  setTimeout(()=>URL.revokeObjectURL(url),0);
  publishNotice('Exported run trace JSON (metadata only; secrets and other runs excluded).');
}
function scheduleTracePoll(){
  stopTracePoll();
  if(!session||!snapshot||page!=='trace'||tracePaused||document.hidden) return;
  traceTimer=setTimeout(()=>{traceTimer=0;readTrace({incremental:true});},TRACE_POLL_MS);
}
async function readTrace(options={}){
  if(!session||!snapshot||page!=='trace') return;
  const run=snapshot.teams.find(t=>t.id===selectedRun)||snapshot.teams[0];
  if(!run){clearTrace();return;}
  stopTracePoll();
  const existing=traceLoad&&traceLoad.runId===run.id?traceLoad.data:null;
  if(typeof navigator!=='undefined'&&navigator.onLine===false){
    traceStatus='offline';
    traceLoad={runId:run.id,data:existing,error:existing?'Offline. Showing last snapshot.':'Offline. Reconnect to load run events.'};
    render();
    return;
  }
  const incremental=Boolean(options.incremental&&existing);
  const cursor=incremental?(existing.events.at(-1)?.seq??0):null;
  const generation=++traceGeneration;
  try{
    const incoming=parseTrace(await api('trace/'+run.id+(cursor===null?'':'?after_seq='+cursor)));
    if(generation!==traceGeneration) return;
    const data=mergeTrace(incremental?existing:null,incoming);
    traceLoad={runId:run.id,data,error:''};
    traceStatus=tracePaused?'paused':'live';
    if(selectedEvent && !data.events.some(event=>event.id===selectedEvent)) selectedEvent=null;
    scheduleTracePoll();
  }catch(e){
    if(generation!==traceGeneration) return;
    if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();return;}
    if(existing){
      traceStatus=(typeof navigator!=='undefined'&&navigator.onLine===false)?'offline':'stale';
      traceLoad={runId:run.id,data:existing,error:traceStatus==='offline'?'Offline. Showing last snapshot.':'Live updates interrupted. Reconnecting from last event.'};
      scheduleTracePoll();
    }else{
      traceStatus='error';
      traceLoad={runId:run.id,data:null,error:e.status===404?'Run events are not available in this Relay runtime.':'Run events could not be read.'};
    }
  }
  render();
}
function connect(){
  if(!loopback) return title('Local console')+line('Open this console from the local Relay service. This page never connects to a remote host.');
  if(loading) return title('Local console')+'<p role="status">Connecting to Relay…</p>';
  return title('Local console')+line('Enter the one-time launch code from the local Relay terminal. Do not enter a Relay owner token or a connector key.')+
    '<form id="connect-form" class="connect-form" autocomplete="off"><label class="field">Local launch code<input required type="password" name="code" autocomplete="off" spellcheck="false" autocapitalize="none" maxlength="256"></label><button class="btn primary">Connect</button></form>';
}
function releaseSection(){
  const r=snapshot.release;
  if(!r) return '<section aria-label="Relay updates"><h2>Updates</h2>'+line('Update status is not available in this Relay runtime.')+'</section>';
  const visible=r.pending.filter(p=>p.visible===true || (p.state==='newer_available' && r.approved));
  const items=visible.map(p=>{
    const attrs='data-digest="'+esc(p.identityDigest)+'" data-version="'+esc(p.version)+'"';
    const eligible=['noticed','snoozed','newer_available'].includes(p.state);
    const decisions=eligible?(r.approved?btn('Switch approval','release-switch','',attrs)+btn('Keep approved release','release-keep','',attrs):btn('Approve this release','release-approve','',attrs))+btn('Remind tomorrow','release-snooze','',attrs)+btn('Skip this version','release-skip','',attrs):'';
    return row('Update '+p.version,p.state,'<p>'+esc(text(p.notes))+'</p>'+pairs([['Version',p.version],['Tag',p.tag],['Severity',p.severity],['Category',p.category],['Identity',p.identityDigest]])+'<div class="actions">'+decisions+btn('Cancel release','release-cancel','danger',attrs)+'</div>',true);
  }).join('');
  const approved=r.approved?row('Approved update '+r.approved.version,'approved',pairs([['Version',r.approved.version],['Identity',r.approved.identityDigest]])+'<div class="actions">'+btn('Cancel approval','release-cancel','danger','data-digest="'+esc(r.approved.identityDigest)+'"')+'</div>'):'';
  const last=r.lastUpdate;
  const retry=last&&last.retryable===true;
  const outcome=last?line(esc(last.state==='activated'?'Update '+last.version+' is installed.':'Update '+last.version+' failed. The previous version was restored.'+(retry?' You can approve it again.':''))):'';
  const again=retry?'<div class="actions">'+btn(r.approved?'Switch approval':'Approve this release',r.approved?'release-switch':'release-approve','','data-digest="'+esc(last.identityDigest)+'" data-version="'+esc(last.version)+'"')+'</div>':'';
  const status=r.available===false?'Update status is unavailable.':r.failureCount>0?'The last update check failed.':!r.lastCheckAt?'No update check has completed yet.':r.pending.length?'Some update reminders are deferred.':r.approved?'An update is approved.':last&&last.state==='failed'?'':'No updates were found at the last check.';
  return '<section aria-label="Relay updates"><h2>Updates</h2>'+line('Current version '+esc(r.currentVersion)+'. '+(r.enabled?'Update checks are on.':'Update checks are off.')+' Last check '+(r.lastCheckAt===null?'not recorded':shownDate(r.lastCheckAt))+', next check '+(r.nextCheckAt===null?'not scheduled':shownDate(r.nextCheckAt))+'.')+outcome+again+approved+items+(!items&&status?line(status):'')+'<div class="actions">'+btn('Check now','release-check')+'</div></section>';
}
function board(){
  const available=snapshot.capabilities.teamBoard;
  const linked=t=>snapshot.capabilities.conversations && snapshot.conversations.some(c=>c.teamId===t.id);
  const teams=!available?line('Team Board is not available in this Relay runtime.'):snapshot.teams.map((t,i)=>row(t.name,t.status,pairs([['Team',t.id]])+(linked(t)?btn('Open conversations','team-threads','','data-row="'+i+'"'):''))).join('')||line('No teams are recorded.');
  const canWrite=snapshot.capabilities.teamWrite===true;
  const questions=(snapshot.questions||[]).map(q=>{
    const runTasks=(snapshot.tasks||[]).filter(t=>t.teamId===q.teamId);
    const affected=runTasks.length?[...new Set(runTasks.map(t=>t.participant))].join(', '):'None recorded';
    const note=canWrite?(q.question===undefined?'Question text is hidden unless conversation text is enabled.':'Record the decision below to resume waiting work.'):(q.question===undefined?'Question text is hidden unless conversation text is enabled. Resolve through local Relay CLI or MCP; console write API is not enabled.':'Resolve through local Relay CLI or MCP; console write API is not enabled.');
    const resolveControl=canWrite?btn('Resolve decision','question-resolve','primary','data-team="'+esc(q.teamId)+'" data-id="'+esc(q.id)+'"'):'<button type="button" class="btn" disabled>Resolve in console (API unavailable)</button>';
    return row('Decision needed · '+q.teamId,'Awaiting decision',pairs([['Team',q.teamId],['Request ID',q.id],...(q.question===undefined?[]:[['Question',q.question]]),['Affected participants',affected]])+line(note)+'<div class="actions">'+btn('Inspect in Run Trace','question-trace','quiet','data-team="'+esc(q.teamId)+'" data-id="'+esc(q.id)+'"')+resolveControl+'</div>',true);
  }).join('');
  const pending=snapshot.capabilities.doorway?snapshot.jobs.filter(j=>j.source==='local'&&j.status==='pending'):[];
  return boardTitle+'<div class="board-spread"><div class="board-work"><section class="priority"><h2>Needs you</h2>'+questions+
    (snapshot.capabilities.doorway?(pending.length?pending.map(j=>row(j.profile,'Pending local review',pairs([['Job',j.id]])+btn('Open Cloud Doorway','nav','','data-page="door"'),true)).join(''):line('No jobs are waiting for local review.')):line('Cloud Doorway is not available in this Relay runtime.'))+
    '</section><section aria-label="Relay teams"><h2>Teams</h2>'+teams+'</section></div><section class="activity"><h2>Conversations</h2>'+
    (snapshot.capabilities.conversations?line(snapshot.conversations.length?'Browse the recorded thread status by team.':'No thread activity is recorded.')+btn('Open conversations','nav','','data-page="threads"'):line('Thread metadata is unavailable.'))+'</section></div>'+releaseSection()+wave;
}
function matchesTrace(value){
  return !traceQuery || String(value||'').toLowerCase().includes(traceQuery);
}
function composerModel(run,draft){
  const participants=(traceLoad?.data?.participants&&traceLoad.data.participants.length)?traceLoad.data.participants:[...new Set((snapshot.tasks||[]).filter(t=>t.teamId===run.id).map(t=>t.participant))];
  const addressees=participants.filter(p=>p!=='lead');
  const recipients=addressees.length?addressees:participants;
  const shared=(snapshot.conversations||[]).filter(c=>c.teamId===run.id&&c.visibility==='team');
  const projects=(snapshot.projects||[]).filter(p=>Array.isArray(p.teamIds)&&p.teamIds.includes(run.id));
  const destinations=[...recipients.map(r=>({value:'direct:'+r,label:'Individual · '+r})),{value:'team:new',label:'Team · start fresh conversation'},...shared.map(t=>({value:'team:'+t.id,label:'Team · existing shared thread '+t.id}))];
  const values=destinations.map(d=>d.value);
  const saved=draft||{};
  let destination=Object.prototype.hasOwnProperty.call(saved,'destination')?saved.destination:(saved.recipient?'direct:'+saved.recipient:'');
  const explicit=destination!=='';
  const staleDestination=explicit&&!values.includes(destination);
  if(!explicit) destination=values[0]||'';
  let projectId=Object.prototype.hasOwnProperty.call(saved,'projectId')?saved.projectId:(projects.length===1?projects[0].id:'');
  const staleProject=projectId!==''&&!projects.some(p=>p.id===projectId);
  const project=projects.find(p=>p.id===projectId)||(staleProject?{id:projectId,path:saved.projectPath||'Unavailable project'}:null);
  const audience=destination.startsWith('direct:')
    ?'Direct message addressed to '+destination.slice(7)+'. Delivered only to that participant.'
    :destination==='team:new'
      ?'Team-visible shared conversation. All run participants can read it: '+(participants.join(', ')||'none recorded')+'.'
      :'Existing shared thread '+destination.slice(5)+'. All run participants can read it: '+(participants.join(', ')||'none recorded')+'.';
  const existing=destination.startsWith('team:')&&destination!=='team:new';
  return {participants,destinations,values,destination,staleDestination,projectId,staleProject,project,projects,audience,existing};
}
function composerView(run,runStatus){
  const model=composerModel(run,composerDrafts.get(run.id));
  const draft=composerDrafts.get(run.id)||{};
  const chosen=model.destinations.find(d=>d.value===model.destination);
  const stale=model.staleDestination||model.staleProject;
  const destinations=model.destinations.map(d=>'<option value="'+esc(d.value)+'" '+(d.value===model.destination?'selected':'')+'>'+esc(d.label)+'</option>').join('')+(model.staleDestination?'<option value="" selected disabled>Unavailable destination</option>':'');
  const projects='<option value="" '+(model.projectId===''?'selected':'')+'>No project</option>'+model.projects.map(p=>'<option value="'+esc(p.id)+'" '+(p.id===model.projectId?'selected':'')+'>'+esc(p.path)+' · '+esc(p.id)+'</option>').join('')+(model.staleProject?'<option value="'+esc(model.projectId)+'" selected disabled>Unavailable project</option>':'');
  const path=model.project?'<strong>'+esc(model.project.path)+'</strong> <span class="muted">· '+esc(model.project.id)+'</span>':'<strong>No project selected</strong>';
  const staleMessage=model.staleDestination?'Saved destination is no longer available. Your draft was kept and will not be sent elsewhere.':model.staleProject?'Saved project is no longer linked to this run. Your draft was kept; choose a project or No project before sending.':'';
  const canCompose=snapshot.capabilities.teamWrite===true && runStatus!=='complete' && model.participants.length>0;
  const composeReason=snapshot.capabilities.teamWrite!==true?'Messaging is disabled until the local console is started with --allow-team-writes.':runStatus==='complete'?'Messaging is disabled for completed runs.':'No recipients are recorded for this run.';
  return '<section class="trace-composer" aria-label="Send message"><h2>Send message</h2>'+
    (canCompose
      ?'<form id="composer-form"><div class="composer-grid"><label class="field selectfield">Project context<select id="composer-project" name="projectId">'+projects+'</select></label><label class="field selectfield">Destination<select id="composer-destination" name="destination">'+destinations+'</select></label></div>'+
        '<p class="composer-path" id="composer-project-path"><span class="muted">Project path</span> '+path+'</p>'+
        '<p class="composer-selection" id="composer-destination-label"><span class="muted">Destination</span> <strong>'+esc(chosen?chosen.label:'Unavailable destination')+'</strong></p>'+
        '<p class="composer-conversation" id="composer-conversation"><span class="muted">Conversation</span> <strong>'+(model.existing?'Existing conversation':'Starting a fresh conversation')+'</strong></p>'+
        '<p class="composer-audience" id="composer-audience" role="status"><span class="muted">Effective audience</span> '+esc(model.audience)+'</p>'+
        '<p class="muted composer-note">Project selection is display context only. Sending uses this run destination and forwards nothing automatically.</p>'+
        '<label class="field">Message<textarea id="composer-body" name="body" required maxlength="2000" rows="3" autocomplete="off">'+esc(draft.body||'')+'</textarea></label>'+
        (stale?'<p role="alert" id="composer-stale" class="composer-stale">'+esc(staleMessage)+'</p>':'')+
        (composerError?'<p role="alert" id="composer-error">'+esc(composerError)+'</p>':'')+
        '<div class="actions"><button class="btn primary" type="submit" '+((busy||stale)?'disabled':'')+'>Send message</button></div></form>'
      :line(composeReason)+'<div class="actions"><button type="button" class="btn" disabled>Send message (disabled)</button></div>')+
    '</section>';
}
function trace(){
  if(!snapshot.capabilities.teamBoard || !snapshot.tasks) return title('Run Trace')+line('Run metadata is not available in this Relay runtime.');
  const run=snapshot.teams.find(t=>t.id===selectedRun)||snapshot.teams[0];
  if(!run) return title('Run Trace')+line('No runs are recorded.');
  const loaded=traceLoad && traceLoad.runId===run.id ? traceLoad : null;
  const sourceTasks=loaded?.data?.tasks || snapshot.tasks.filter(t=>t.teamId===run.id);
  const tasks=sourceTasks.filter(t=>matchesTrace(t.id)||matchesTrace(t.participant)||matchesTrace(t.status));
  const task=tasks.find(t=>t.id===selectedTask)||tasks[0];
  const events=loaded?.data?.events || [];
  const latest=events.at(-1);
  const chosen=events.find(event=>event.id===selectedEvent)||latest;
  const inspecting=!!(chosen && latest && chosen.id!==latest.id);
  const visible=events.filter(event=>(!inspecting || event.seq<=chosen.seq) && (matchesTrace(event.id)||matchesTrace(event.kind)||matchesTrace(event.actor)||matchesTrace(event.assignmentId)||matchesTrace(event.threadId)));
  const current=visible.find(event=>event.id===chosen?.id)||visible.at(-1);
  const picker='<label class="field selectfield">Run<select id="run-picker">'+snapshot.teams.map((t,i)=>'<option value="'+i+'" '+(t===run?'selected':'')+'>'+esc(t.name)+' · '+esc(t.id)+'</option>').join('')+'</select></label>';
  const search='<label class="field selectfield">Search<input id="trace-search" type="search" value="'+esc(traceQuery)+'" autocomplete="off" spellcheck="false"></label>';
  const list=tasks.map((t,i)=>'<button type="button" class="trace-task" data-act="trace-task" data-row="'+i+'" aria-pressed="'+(t===task)+'"><strong>'+esc(t.participant)+'</strong>'+state(t.status)+'</button>').join('');
  const detail=task?'<section class="trace-detail" aria-label="Selected task"><h2>Selected task</h2>'+pairs([['Assignment',task.id],['Participant',task.participant],['Status',task.status.replaceAll('_',' ')],['Updated',new Date(task.updatedAt*1000).toLocaleString()],['Depends on',task.dependencies.join(', ')||'None recorded']])+'</section>':'';
  const activity=visible.map(event=>'<button type="button" class="trace-event" data-act="trace-event" data-id="'+esc(event.id)+'" aria-pressed="'+(current && event.id===current.id)+'"><strong>'+esc(event.kind)+'</strong><span>'+esc(event.actor)+'</span></button>').join('');
  const resumedEvent=current&&(current.kind==='user_question'||current.kind==='user_answer')?events.find(e=>e.seq>current.seq&&e.kind!=='user_question'&&e.kind!=='user_answer'):null;
  const inspectorFields=current?[['Event',current.id],['Sequence',String(current.seq)],['Kind',current.kind],...(current.kind==='message'?[['Visibility',current.visibility==='team'?'team (shared thread)':'direct (addressed)']]:[]),['Actor',current.actor],['Recipient',current.recipient||'None recorded'],['Thread',current.threadId||'None recorded'],['Assignment',current.assignmentId||'None recorded'],['Created',new Date(current.createdAt*1000).toLocaleString()],['Source',current.source],...(current.kind==='user_question'||current.kind==='user_answer'?[['Observed resumption',resumedEvent?'Observed at #'+resumedEvent.seq+' ('+resumedEvent.kind+')':'No — worker waiting for next execution event']]:[])]:[];
  const inspector=current?'<section class="trace-detail" aria-label="Selected event"><h2>Selected event</h2>'+pairs(inspectorFields)+'</section>':line(loaded?.error|| (traceQuery?'No matching events.':loaded?'No events are recorded for this run.':'Loading run events…'));
  const hiddenCount=inspecting?events.filter(event=>event.seq>chosen.seq).length:0;
  const history=inspecting?'<p class="trace-history" role="status">Inspecting history ('+hiddenCount+' newer '+(hiddenCount===1?'event':'events')+' hidden). Later events stay hidden until you return to Latest.</p>'+btn('Latest','trace-latest','quiet'):'';
  const statusLabel={live:'Live',paused:'Paused',stale:'Stale',offline:'Offline',error:'Error',idle:'Connecting'}[traceStatus]||'Connecting';
  const pendingDecisions=(snapshot.questions||[]).filter(q=>q.teamId===run.id);
  const blockerResolve=snapshot.capabilities.teamWrite===true?pendingDecisions.map(q=>btn('Resolve '+esc(q.id),'question-resolve','primary','data-team="'+esc(q.teamId)+'" data-id="'+esc(q.id)+'"')).join(''):'<button type="button" class="btn" disabled>Resolve in console (API unavailable)</button>';
  const blockerBanner=pendingDecisions.length?'<div class="trace-blocker" role="status" aria-label="Pending decisions">'+state(pendingDecisions.length+(pendingDecisions.length===1?' decision needed':' decisions needed'),true)+pendingDecisions.map(q=>btn('Open '+esc(q.id),'trace-event','quiet','data-id="'+esc(q.id)+'"')).join('')+blockerResolve+'</div>':'';
  const liveControls='<div class="trace-controls" role="status" aria-label="Trace stream status">'+state(statusLabel,traceStatus==='stale'||traceStatus==='offline'||traceStatus==='error')+btn(tracePaused?'Resume live':'Pause live','trace-pause','quiet')+btn(traceStatus==='stale'||traceStatus==='offline'||traceStatus==='error'?'Reconnect':'Sync now','trace-reconnect','quiet')+btn('Export run JSON','trace-export','quiet',loaded?.data?'':'disabled')+(loaded?.error?'<span class="muted">'+esc(loaded.error)+'</span>':'')+'</div>';
  const laneOrder=[];const laneMap=new Map();
  for(const event of visible){
    if(!laneMap.has(event.actor)){laneOrder.push(event.actor);laneMap.set(event.actor,[]);}
    laneMap.get(event.actor).push(event);
  }
  const lanes=laneOrder.map(actor=>{
    const deps=[...new Set(sourceTasks.filter(t=>t.participant===actor).flatMap(t=>t.dependencies))];
    const nodes=laneMap.get(actor).map(event=>'<button type="button" class="lane-node" data-act="trace-event" data-id="'+esc(event.id)+'" aria-pressed="'+(current && event.id===current.id)+'"><span>#'+event.seq+'</span><strong>'+esc(event.kind)+'</strong></button>').join('');
    return '<div class="trace-lane"><div class="lane-head"><strong>'+esc(actor)+'</strong>'+(deps.length?'<span class="muted">Depends on: '+esc(deps.join(', '))+'</span>':'')+'</div><div class="lane-track">'+nodes+'</div></div>';
  }).join('');
  const truncated=loaded?.data?.truncated?line('Only the 200 most recent events are shown for this run.'):'';
  const emptyTasks=traceQuery?'No matching tasks.':snapshot.tasks.length>=200?'No tasks for this run are in the displayed records.':'No tasks are recorded for this run.';
  const runStatus=loaded?.data?.status||run.status;
  const composer=composerView(run,runStatus);
  return title('Run Trace')+picker+search+'<p class="trace-run">'+esc(run.name)+' '+state(runStatus)+'</p>'+blockerBanner+liveControls+history+(lanes?'<section class="trace-lanes" aria-label="Agent lanes"><h2>Agent lanes</h2>'+lanes+'</section>':'')+'<div class="trace-layout"><section aria-label="Run tasks"><h2>Tasks</h2>'+(list||line(emptyTasks))+(snapshot.tasks.length>=200?line('Only the 200 most recently updated assignments are shown across runs.'): '')+'</section>'+detail+'</div><div class="trace-layout"><section aria-label="Run activity"><h2>Activity</h2>'+(activity||line(loaded?.error|| (traceQuery?'No matching events.':'No events are recorded for this run.')))+truncated+'</section>'+inspector+'</div>'+composer;
}
function conversations(){
  if(!snapshot.capabilities.conversations) return title('Conversations')+line('Thread metadata is not available in this Relay runtime.');
  const list=snapshot.conversations.filter(c=>!selectedTeam||selectedTeam===c.teamId);
  const item=list.find(c=>c.id===selectedThread&&c.teamId===selectedThreadTeam)||list[0];
  const all=selectedTeam?btn('All teams','all-threads'):'';
  if(!item) return title('Conversations')+all+line('No conversations are recorded.');
  return title('Conversations')+all+'<label class="field selectfield">Thread<select id="thread-picker">'+list.map((c,i)=>'<option value="'+i+'" '+(item===c?'selected':'')+'>'+esc(c.id)+' · '+esc(c.teamId)+'</option>').join('')+'</select></label>'+
    '<ol class="messages" aria-label="Thread status"><li><div class="between"><strong class="thread-id">'+esc(item.id)+'</strong>'+state(item.status)+'</div>'+pairs([['Team',item.teamId]])+
    '</li></ol>'+(snapshot.capabilities.conversationText?btn('Load message text','load-text','quiet')+'<section id="thread-messages" aria-label="Local thread messages" aria-live="polite"></section>':line('Message text is disabled for this local console.'));
}
function apiKeys(){
  if(!snapshot.capabilities.keys) return title('API Keys')+line('Connector key management is disabled in this Relay runtime.');
  const keys=snapshot.keys.map((k,i)=>row(k.name,k.active?'Active':'Inactive or expired',
      pairs([['Permissions','Submit and read status for the selected profiles'],['Profiles',k.profiles.join(', ')],['Expiry',shownDate(k.expiresAt)]])+
      (snapshot.capabilities.keysWrite?'<div class="actions">'+btn('Replace','replace','','data-row="'+i+'"')+btn('Revoke','revoke','danger','data-row="'+i+'"')+'</div>':''))).join('');
  return '<div class="pagehead"><h1>API Keys</h1>'+(snapshot.capabilities.keysWrite?btn('Create key','create','primary',snapshot.profiles.length?'':'disabled'):'')+'</div>'+
    '<section aria-label="Connector keys">'+(keys||line('No connector keys are recorded.'))+
    (!snapshot.capabilities.keysWrite?line('Key changes are disabled. This view shows current permissions only.'):!snapshot.profiles.length?line('Configure at least one eligible profile locally before creating a key.'):'')+'</section>';
}
function doorway(){
  if(!snapshot.capabilities.doorway) return title('Cloud Doorway')+line('Cloud Doorway is disabled in this Relay runtime.');
  const jobs=snapshot.jobs.map((j,i)=>row(j.profile,j.status,pairs([['Job',j.id],['Source',j.source],['Expiry',shownDate(j.expiresAt)]])+
    (j.source==='local'&&j.status==='pending'?(snapshot.capabilities.jobDeny?'<div class="actions">'+btn('Deny job','deny','danger','data-row="'+i+'"')+'</div>':'')+line('Approval can spend worker credits. Inspect the request locally, then approve the exact digest from your Relay terminal:')+'<pre><code>python3 -m src.cloud_doorway --state &lt;local-state&gt; inspect JOB\npython3 -m src.cloud_doorway --state &lt;local-state&gt; --relay-port &lt;local-relay-port&gt; --inbox-port &lt;inbox-loopback-port&gt; approve JOB DIGEST_FROM_INSPECT</code></pre>' +line('Imported jobs require fresh authority from the chosen loopback inbox. Omit the inbox option only for direct local jobs.'):
    j.source==='inbox'?line('This request is in the inbox. It cannot be approved or denied here before local import.'):''),
    j.source==='local'&&j.status==='pending')).join('');
  return title('Cloud Doorway')+line('Read actual request status. This console cannot submit work, approve dispatch, or retry uncertain jobs.')+
    '<section class="joblist" aria-label="Doorway jobs">'+(jobs||line('No doorway jobs are recorded.'))+'</section>';
}
function render(){
  nav.innerHTML=Object.entries(views).map(([p,label])=>'<button type="button" data-act="nav" data-page="'+p+'" '+(p===page?'aria-current="page"':'')+(!session?' disabled':'')+'>'+label+'</button>').join('');
  out.dataset.page=(session&&snapshot)?page:'connection';
  const controls=session?'<div class="actions" aria-label="Local console session">'+btn('Refresh','refresh','quiet',loading||busy?'disabled':'')+btn('Disconnect','disconnect','quiet',busy?'disabled':'')+'</div>':'';
  const err=connectionError?'<p class="live-status" role="alert">'+esc(connectionError)+'</p>':'';
  out.innerHTML = !session ? err+connect()
    : loading&&!snapshot ? title(views[page])+controls+'<p role="status">Loading Relay state…</p>'
    : !snapshot ? title(views[page])+controls+err
    : ({board,trace,threads:conversations,keys:apiKeys,door:doorway}[page])()+controls;
  if(!notice) document.querySelector('#toast').textContent='';
  syncWave();
  paintThread();
}
function activeThread(){
  if(!session||!snapshot?.capabilities.conversationText||page!=='threads') return null;
  const list=snapshot.conversations.filter(c=>!selectedTeam||selectedTeam===c.teamId);
  return list.find(c=>c.id===selectedThread&&c.teamId===selectedThreadTeam)||list[0];
}
function paintThread(){
  const node=out.querySelector('#thread-messages'), item=activeThread();
  if(!node||!item||!threadLoad||item.id!==threadLoad.id||item.teamId!==threadLoad.teamId) return;
  node.replaceChildren();
  if(threadLoad.label){node.textContent=threadLoad.label;return;}
  const list=document.createElement('ol');
  list.className='messages';
  for(const msg of threadLoad.messages){
    const li=document.createElement('li'), heading=document.createElement('strong'), body=document.createElement('p');
    heading.textContent=msg.actor+' · '+msg.kind; body.className='thread-body'; body.textContent=msg.body;
    li.append(heading,body);list.append(li);
  }
  if(!list.childElementCount) node.textContent='No messages are recorded for this thread.';
  else node.append(list);
}
async function readThread(){
  const t=activeThread();
  if(!t) return;
  const gen=++threadGeneration;
  threadLoad={id:t.id,teamId:t.teamId,label:'Loading messages…'}; paintThread();
  // Path segments are bounded IDs rather than user-entered relative paths.
  if(![t.id,t.teamId].every(id=>/^[A-Za-z0-9_.:@-]{1,160}$/.test(id)&&id!=='.'&&id!=='..')){
    threadLoad.label='This thread cannot be opened safely.';paintThread();return;
  }
  try{
    const r=await api('conversations/'+encodeURIComponent(t.teamId)+'/'+encodeURIComponent(t.id));
    if(gen!==threadGeneration) return;
    if(r?.id!==t.id||r.teamId!==t.teamId||!Array.isArray(r.messages)||!r.messages.every(m=>m&&['kind','actor','body'].every(k=>typeof m[k]==='string'))) throw new Error('bad-thread');
    threadLoad={id:t.id,teamId:t.teamId,messages:r.messages};
  }catch(e){
    if(gen!==threadGeneration) return;
    if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();return;}
    threadLoad.label='Message text could not be read.';
  }
  paintThread();
}
function openAction(op,rowIndex){
  if(!snapshot || !session || loading || busy) return;
  const key=['replace','revoke'].includes(op)?snapshot.keys[rowIndex]:null;
  const job=op==='deny'?snapshot.jobs[rowIndex]:null;
  if(op==='deny' && (!snapshot.capabilities.doorway || !snapshot.capabilities.jobDeny || job?.source!=='local' || job?.status!=='pending')) return;
  if(op!=='deny' && (!snapshot.capabilities.keys || !snapshot.capabilities.keysWrite)) return;
  if((op==='replace'||op==='revoke')&&!key) return;
  if(op==='create'&&!snapshot.profiles.length) return;
  const ttl='<label class="field">Lifetime in seconds (300–3600)<input type="number" name="ttl" required min="300" max="3600" step="1" value="900"></label>';
  const confirm={
    create:['Create a connector key','The key can submit jobs and read status for only the selected profiles. It cannot approve or dispatch work.'],
    replace:['Replace connector key','This immediately invalidates '+key?.name+' and creates a new secret with the exact same profiles: '+key?.profiles.join(', ')+'.'],
    revoke:['Revoke connector key','This invalidates '+key?.name+'. It does not cancel imported jobs; check Cloud Doorway for their current status.'],
    deny:['Deny this job','This denies pending job '+job?.id+' for profile '+job?.profile+'.']
  }[op];
  const pick=op==='create'?'<label class="field">Key name<input type="text" name="name" required maxlength="64" autocomplete="off"></label><fieldset class="live-group"><legend>Allowed profiles</legend>'+
    snapshot.profiles.map((p,i)=>'<label><input type="checkbox" name="profile" value="'+i+'"> '+esc(p)+'</label>').join('')+'</fieldset>':'';
  dialog.innerHTML='<h2 id="dialogtitle">'+confirm[0]+'</h2><p>'+esc(confirm[1])+'</p><form id="action-form">'+pick+(op==='create'||op==='replace'?ttl:'')+
    '<p role="alert" id="action-error"></p><div class="actions">'+btn('Cancel','close')+'<button class="btn primary" type="submit">Confirm '+op+'</button></div></form>';
  action={op,key,job,profiles:snapshot.profiles.slice()};
  dialog.showModal();
}
function openDecisionResolve(teamId, questionId){
  if(!snapshot || !snapshot.capabilities.teamWrite || busy || loading) return;
  const q=(snapshot.questions||[]).find(item=>item.teamId===teamId && item.id===questionId);
  if(!q) return;
  const context=pairs([['Team',q.teamId],['Request ID',q.id],...(q.question===undefined?[]:[['Question',q.question]])]);
  dialog.innerHTML='<h2 id="dialogtitle">Resolve decision</h2>'+context+'<form id="action-form"><label class="field">Decision / answer<textarea name="answer" required maxlength="2000" rows="4" autocomplete="off"></textarea></label><p role="alert" id="action-error"></p><div class="actions">'+btn('Cancel','close')+'<button class="btn primary" type="submit">Confirm resolution</button></div></form>';
  action={op:'decision-resolve',teamId:q.teamId,questionId:q.id};
  dialog.showModal();
}
function showKey(key){
  clearDialog();
  dialog.innerHTML='<h2 id="dialogtitle">Save the connector key now</h2><p>Relay will not show this secret again. Copy it only to your trusted connector.</p>'+
    '<label class="field live-notice">One-time connector secret<input type="text" id="revealed-key" readonly autocomplete="off" spellcheck="false"></label><div class="actions">'+btn('Done','close')+'</div>';
  dialog.querySelector('#revealed-key').value=key;
  dialog.showModal();
}
async function sendComposerMessage(form){
  if(!session || busy || loading || !snapshot || snapshot.capabilities.teamWrite!==true) return;
  const run=snapshot.teams.find(t=>t.id===selectedRun)||snapshot.teams[0];
  if(!run) return;
  const generation=sessionGeneration;
  const data=new FormData(form);
  const rawBody=text(data.get('body'));
  const body=rawBody.trim();
  const prev=composerDrafts.get(run.id)||{};
  const current=composerModel(run,prev);
  let destination=data.get('destination');
  if(destination===undefined||destination===null||destination===''){
    const legacyRecipient=text(data.get('recipient')).trim();
    destination=legacyRecipient?'direct:'+legacyRecipient:(current.destination||'');
  }else destination=text(destination);
  const projectField=data.get('projectId');
  const projectId=projectField===undefined||projectField===null?current.projectId:text(projectField);
  const model=composerModel(run,{destination,projectId,projectPath:prev.projectPath});
  const saved={...prev,destination,projectId,projectPath:model.project?.path||prev.projectPath||'',body:rawBody};
  if(destination.startsWith('direct:')) saved.recipient=destination.slice(7); else delete saved.recipient;
  composerDrafts.set(run.id,saved);
  if(model.staleDestination){composerError='Saved destination is no longer available. Your draft was kept; choose a destination before sending.';render();return;}
  if(!destination || !model.values.includes(destination)){composerError='Select a destination and enter a message up to 2000 characters.';render();return;}
  if(model.staleProject){composerError='Saved project is no longer linked to this run. Your draft was kept; choose a project or No project before sending.';render();return;}
  if(!body || body.length>2000){composerError='Select a destination and enter a message up to 2000 characters.';render();return;}
  composerError='';
  const payload={teamId:run.id,body};
  if(destination.startsWith('direct:')) payload.recipient=destination.slice(7);
  else {payload.visibility='team';if(destination!=='team:new') payload.threadId=destination.slice(5);}
  busy=true;render();
  try{
    const res=await api('messages','POST',payload);
    if(generation!==sessionGeneration) return;
    if(res?.ok!==true) throw new Error('bad-response');
    composerDrafts.delete(run.id);
    publishNotice(payload.recipient?'Message sent to '+payload.recipient+'.':payload.threadId?'Reply sent to shared thread '+payload.threadId+'.':'Shared team message sent.');
  }catch(e){
    if(generation!==sessionGeneration) return;
    if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';}
    else if(e.status===403) composerError='Messaging is disabled or unauthorized.';
    else if(e.status===404) composerError='Run, recipient, or conversation was not found.';
    else if(e.status===409) composerError='Message could not be sent because the run is closed or reached its message limit.';
    else composerError='Message was not confirmed. Your draft was kept so you can review and retry.';
  }finally{
    if(generation===sessionGeneration){
      busy=false;
      if(session && page==='trace' && !composerError) await readTrace({incremental:Boolean(traceLoad?.data)});
      else render();
    }else if(!session&&connectionError) render();
  }
}
async function commit(form){
  if(!action || !session || busy || loading || !snapshot) return;
  const generation=sessionGeneration;
  if(action.op==='decision-resolve'){
    const {teamId,questionId}=action;
    const data=new FormData(form);
    const answer=text(data.get('answer')).trim();
    const fault=message=>{const node=dialog.querySelector('#action-error');if(node) node.textContent=message;};
    if(!answer || answer.length>2000) return fault('Enter a decision answer up to 2000 characters.');
    busy=true;
    form.querySelectorAll('button,input,textarea').forEach(control=>control.disabled=true);
    try{
      const res=await api('decisions/resolve','POST',{teamId,questionId,answer});
      if(generation!==sessionGeneration) return;
      if(res?.ok!==true) throw new Error('bad-response');
      clearDialog();
      publishNotice(res.idempotent?'Decision was already recorded with the same answer.':'Decision recorded.');
    }catch(e){
      if(generation!==sessionGeneration) return;
      clearDialog();
      if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';}
      else if(e.status===403) publishNotice('Decision resolution is disabled or unauthorized.');
      else if(e.status===404) publishNotice('Decision request was not found.');
      else if(e.status===409) publishNotice('Decision was already resolved or the run is closed. Review current state.');
      else publishNotice('Change not confirmed. Check current state before retrying.');
    }finally{
      if(generation===sessionGeneration){busy=false;await refresh({quiet:true});}
      else if(!session&&connectionError) render();
    }
    return;
  }
    if(action.op==='release-consent'){
    const {endpoint,payload}=action;
    busy=true;clearDialog();
    try{await api('release/'+endpoint,'POST',payload);if(generation===sessionGeneration)publishNotice('Approval saved for version '+payload.version+'.');}
    catch(e){if(generation===sessionGeneration){if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';}else publishNotice('Approval not confirmed. Check current state before retrying.');}}
    finally{if(generation===sessionGeneration){busy=false;await refresh({quiet:true});}}
    return;
  }
  const {op,key,job,profiles}=action, data=new FormData(form);
  const selected=data.getAll('profile').map(index=>profiles[Number(index)]);
  const fault=message=>{const node=dialog.querySelector('#action-error');if(node) node.textContent=message;};
  const name=text(data.get('name')).trim();
  if(op==='create'&&(!name||!selected.length||selected.some(p=>!p))) return fault('Enter a name and select at least one profile.');
  const ttlSeconds=Number(data.get('ttl'));
  if((op==='create'||op==='replace')&&(!Number.isInteger(ttlSeconds)||ttlSeconds<300||ttlSeconds>3600)) return fault('Choose a lifetime from 300 to 3600 seconds.');
  const [path,payload]={
    create:['keys',{name,profiles:selected,ttlSeconds}],replace:['keys/replace',{name:key?.name,revision:key?.revision,ttlSeconds}],
    revoke:['keys/revoke',{name:key?.name,revision:key?.revision}],deny:['jobs/deny',{id:job?.id}]
  }[op];
  busy=true;
  form.querySelectorAll('button,input').forEach(control=>control.disabled=true);
  let result=null;
  try {
    result=await api(path,'POST',payload);
    if(generation!==sessionGeneration) return;
    if(op==='create'||op==='replace'){
      if(typeof result?.key!=='string'||!result.key) throw new Error('bad-response');
      showKey(result.key);
    } else {
      if(result?.ok!==true) throw new Error('bad-response');
      clearDialog();
      publishNotice(op==='deny'?'Job denied.':'Key revoked.');
    }
  } catch(e){
    if(generation!==sessionGeneration) return;
    clearDialog();
    if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';}
    else if(e.status===409) publishNotice(op==='deny'?'The job changed. Review its current status before trying again.':'The key changed. Review the current key and confirm again.');
    else publishNotice('Change not confirmed. Check current state before retrying. A lost secret cannot be recovered.');
  } finally {
    result=null;
    if(generation===sessionGeneration){busy=false;await refresh({quiet:true});}
    else if(!session&&connectionError) render();
  }
}
document.addEventListener('click',async ev=>{
  const b=ev.target.closest('button[data-act]');
  if(!b||b.disabled) return;
  const {act,page:p,row:r}=b.dataset;
  if(act==='close'){clearDialog();return;}
  if(!session || busy || dialog.open) return;
  if(act==='nav' && Object.hasOwn(views,p)){clearThread();if(p!=='trace') stopTracePoll();page=p;if(p==='threads'){selectedTeam=null;selectedThread=null;selectedThreadTeam=null;}if(p==='trace'){clearTrace();render();await readTrace();}else render();nav.querySelector('[aria-current=page]')?.focus();return;}
  if(act==='refresh'){publishNotice('');await refresh();return;}
  if(act==='disconnect'){
    const generation=sessionGeneration;
    busy=true;render();
    try{await api('session','DELETE');if(generation!==sessionGeneration)return;signedOut();connectionError='';}
    catch(e){if(generation!==sessionGeneration)return;signedOut();connectionError=e.status===401?'':'Local view cleared, but server session termination was not confirmed.';}
    publishNotice('');render();
    return;
  }
  if(act==='trace-task'){const run=snapshot.teams.find(t=>t.id===selectedRun)||snapshot.teams[0];const tasks=(traceLoad?.data?.tasks||snapshot.tasks.filter(t=>t.teamId===run?.id)).filter(t=>matchesTrace(t.id)||matchesTrace(t.participant)||matchesTrace(t.status));selectedTask=tasks[Number(r)]?.id||null;render();out.querySelector('.trace-task[aria-pressed=true]')?.focus();return;}
  if(act==='trace-event'){selectedEvent=b.dataset.id||null;render();out.querySelector('.trace-event[aria-pressed=true]')?.focus();return;}
  if(act==='trace-latest'){selectedEvent=null;render();out.querySelector('[data-act=trace-latest]')?.focus();return;}
  if(act==='trace-pause'){tracePaused=!tracePaused;if(tracePaused){stopTracePoll();if(traceLoad?.data) traceStatus='paused';render();}else{traceStatus=traceLoad?.data?'live':'idle';render();await readTrace({incremental:Boolean(traceLoad?.data)});}return;}
  if(act==='trace-reconnect'){await readTrace({incremental:Boolean(traceLoad?.data)});return;}
  if(act==='trace-export'){if(traceLoad?.data) downloadRunExport(traceLoad.data);return;}
  if(act==='question-resolve'){openDecisionResolve(b.dataset.team||'',b.dataset.id||'');return;}
  if(act==='question-trace'){selectedRun=b.dataset.team||null;selectedTask=null;clearTrace();selectedEvent=b.dataset.id||null;page='trace';render();await readTrace();return;}
  if(act==='load-text'){await readThread();return;}
  if(act==='all-threads'){clearThread();selectedTeam=null;selectedThread=null;selectedThreadTeam=null;render();out.querySelector('#thread-picker')?.focus();return;}
  if(act==='team-threads' && snapshot?.capabilities.conversations){selectedTeam=snapshot.teams[Number(r)]?.id||null;selectedThread=null;selectedThreadTeam=null;page='threads';render();out.querySelector('#thread-picker')?.focus();return;}
  if(act.startsWith('release-')&&snapshot){
    const ep=act.slice(8), payload=ep==='check'?{}:(ep==='approve'||ep==='switch')?{identityDigest:b.dataset.digest||'',version:b.dataset.version||'',confirm:true}:{identityDigest:b.dataset.digest||''};
    if(ep!=='check'&&!payload.identityDigest) return;
    if(ep==='approve'||ep==='switch'){
      if(!payload.version) return;
      dialog.innerHTML='<h2 id="dialogtitle">Confirm update approval</h2><p>'+esc((ep==='switch'?'Replace the current approval and approve':'Approve')+' version '+payload.version+' for this installation? This approval applies to the exact release identity '+payload.identityDigest+'.')+'</p><form id="action-form"><div class="actions">'+btn('Cancel','close')+'<button class="btn primary" type="submit">Confirm approval</button></div></form>';
      action={op:'release-consent',endpoint:ep,payload};dialog.showModal();return;
    }
    busy=true;
    try{const result=await api('release/'+ep,'POST',payload);publishNotice(ep==='check'&&result.checkOutcome!=='success'?'Update check did not complete. Check current state before retrying.':'Update state saved.');}
    catch(e){if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';}else publishNotice('Change not confirmed. Check current state before retrying.');}
    finally{busy=false;await refresh({quiet:true});}
    return;
  }
  if(['create','replace','revoke','deny'].includes(act)) openAction(act,Number(r));
});
document.addEventListener('change',e=>{
  if(!snapshot) return;
  if(e.target.id==='run-picker'){selectedRun=snapshot.teams[Number(e.target.value)]?.id||null;selectedTask=null;composerError='';clearTrace();render();readTrace();out.querySelector('#run-picker')?.focus();return;}
  if(e.target.id==='composer-project'||e.target.id==='composer-destination'){
    const run=snapshot.teams.find(t=>t.id===selectedRun)||snapshot.teams[0];
    if(!run) return;
    const prev=composerDrafts.get(run.id)||{};
    const model=composerModel(run,prev);
    const destination=prev.destination!==undefined?prev.destination:model.destination;
    const projectId=prev.projectId!==undefined?prev.projectId:model.projectId;
    if(e.target.id==='composer-project'){
      const selected=(snapshot.projects||[]).find(p=>p.id===e.target.value);
      composerDrafts.set(run.id,{...prev,destination,recipient:destination.startsWith('direct:')?destination.slice(7):undefined,projectId:e.target.value,projectPath:selected?selected.path:''});
    }else{
      if(!model.values.includes(e.target.value)) return;
      const value=e.target.value;
      composerDrafts.set(run.id,{...prev,destination:value,recipient:value.startsWith('direct:')?value.slice(7):undefined,projectId,projectPath:prev.projectPath||model.project?.path||''});
    }
    composerError='';render();return;
  }
  if(e.target.id!=='thread-picker') return;
  const item=snapshot.conversations.filter(c=>!selectedTeam||c.teamId===selectedTeam)[Number(e.target.value)];
  if(!item) return;
  clearThread();selectedThread=item.id;selectedThreadTeam=item.teamId; render(); out.querySelector('#thread-picker')?.focus();
});
document.addEventListener('submit',async ev=>{
  const form=ev.target;
  if(!['connect-form','action-form','composer-form'].includes(form.id)) return;
  ev.preventDefault();
  if(form.id==='action-form'){await commit(form);return;}
  if(form.id==='composer-form'){await sendComposerMessage(form);return;}
  if(!loopback||loading||session) return;
  const generation=sessionGeneration;
  const data=new FormData(form);
  const input=form.elements.code;
  input.value='';
  loading=true;connectionError='';render();
  try{const next=csrfOf(await api('session','POST',{code:data.get('code')}));if(generation!==sessionGeneration)return;session=next;}
  catch(e){if(generation!==sessionGeneration)return;connectionError=e.status===401?'Launch code not accepted. Generate a new one in the local terminal.':'Could not connect to the local Relay console.';}
  finally{data.delete('code');if(generation===sessionGeneration)loading=false;}
  if(session) await refresh(); else render();
});
document.addEventListener('input',e=>{
  if(e.target.id==='composer-body'){
    const run=snapshot.teams.find(t=>t.id===selectedRun)||snapshot.teams[0];
    if(run){
      const prev=composerDrafts.get(run.id)||{};
      const model=composerModel(run,prev);
      const destination=prev.destination!==undefined?prev.destination:model.destination;
      const projectId=prev.projectId!==undefined?prev.projectId:model.projectId;
      composerDrafts.set(run.id,{...prev,destination,recipient:destination.startsWith('direct:')?destination.slice(7):undefined,projectId,projectPath:prev.projectPath||model.project?.path||'',body:e.target.value});
    }
    return;
  }
  if(e.target.id!=='trace-search') return;
  traceQuery=e.target.value.trim().toLowerCase();
  render();
  const field=out.querySelector('#trace-search');
  if(field){field.focus();field.setSelectionRange(field.value.length,field.value.length);}
});
document.addEventListener('keydown',ev=>{
  if(page!=='trace'||!traceLoad?.data||ev.target.closest('input,select,textarea')) return;
  const events=traceLoad.data.events;
  if(!events.length) return;
  const latest=events.at(-1);
  const index=Math.max(0, events.findIndex(event=>event.id===(selectedEvent||latest.id)));
  if(ev.key==='ArrowLeft'||ev.key==='ArrowRight'){
    ev.preventDefault();
    const next=ev.key==='ArrowLeft'?Math.max(0,index-1):Math.min(events.length-1,index+1);
    selectedEvent=next===events.length-1?null:events[next].id;
    render();
  }
  if(ev.key==='End'){selectedEvent=null;render();}
});
dialog.addEventListener('cancel',ev=>{ev.preventDefault();if(!busy)clearDialog();});
addEventListener('pagehide',()=>{
  signedOut();render();
});
addEventListener('pageshow',ev=>{if(ev.persisted) resume();});
async function resume(){
  if(!loopback){render();return;}
  const generation=sessionGeneration;
  loading=true;render();
  try{const next=csrfOf(await api('session'));if(generation!==sessionGeneration)return;session=next;}
  catch(e){if(generation!==sessionGeneration)return;connectionError=e.status===401?'':'Could not connect to the local Relay console.';}
  finally{if(generation===sessionGeneration)loading=false;}
  if(session) await refresh(); else render();
}
resume();
