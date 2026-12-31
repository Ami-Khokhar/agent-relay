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
document.addEventListener('visibilitychange',refreshWave);

const views={board:'Team Board',trace:'Run Trace',threads:'Conversations',keys:'API Keys',door:'Cloud Doorway',chat:'Chat',terminal:'Terminal'};
const out=document.querySelector('#view'), dialog=document.querySelector('#keydialog'), nav=document.querySelector('#nav');
const origin=location.origin;
const loopback=location.protocol==='http:' && ['127.0.0.1','[::1]','localhost'].includes(location.hostname);
let page='board', session=null, snapshot=null, selectedTeam=null, selectedThread=null, selectedThreadTeam=null, selectedRun=null, selectedTask=null;
let loading=false, connectionError='', notice='', action=null, busy=false;
let threadLoad=null, threadGeneration=0, sessionGeneration=0;
let termSessions=null, termAttach=null, termConflict='', termObj=null, termEl=null, termTimer=0, termCursor=0, termLoading=false, termResizeFn=null;
let chatAgents=null, chatAgentsLoading=false, chatStarting=false, chatSending=false, chatPrefBusy=false;
let chatSession=null, chatTurn=null, chatEvents=[], chatCursor=0, chatStatus='idle', chatOutcome=null, chatStats=null, chatPermissions=[];
let chatPollTimer=0, chatFallback=null, chatSessionList=null, chatSessionLoading=false;
function clearThread(){threadLoad=null;threadGeneration++;}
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
function stopTerm(){if(termTimer)clearInterval(termTimer);termTimer=0;if(termResizeFn){removeEventListener('resize',termResizeFn);termResizeFn=null;}if(termObj){try{termObj.dispose();}catch(e){}termObj=null;termEl=null;}}
function stopChatPoll(){if(chatPollTimer)clearTimeout(chatPollTimer);chatPollTimer=0;}
function resetChat(){stopChatPoll();chatAgents=null;chatAgentsLoading=false;chatStarting=false;chatSending=false;chatPrefBusy=false;chatSession=null;chatTurn=null;chatEvents=[];chatCursor=0;chatStatus='idle';chatOutcome=null;chatStats=null;chatPermissions=[];chatFallback=null;chatSessionList=null;chatSessionLoading=false;}
function signedOut(){
  stopTerm();termAttach=null;termSessions=null;termConflict='';resetChat();
  sessionGeneration++;busy=false;loading=false;
  session=null; snapshot=null; selectedTeam=null; selectedThread=null; selectedThreadTeam=null; selectedRun=null; selectedTask=null; clearDialog();clearThread();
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
  if(!res.ok){let data=null;try{data=await res.json();}catch(e){}throw Object.assign(new Error('request-failed'),{status:res.status,data});}
  if(res.status===204) return {};
  return res.json();
}
function parseSummary(data){
  if(!data || typeof data!=='object' || !data.capabilities || !['teamBoard','conversations','conversationText','keys','keysWrite','doorway','jobDeny','approval'].every(k=>typeof data.capabilities[k]==='boolean')
    || !['teams','conversations','keys','jobs','profiles'].every(k=>Array.isArray(data[k]))) throw new Error('bad-summary');
  // A shape error disables all mutations instead of displaying fabricated empty/current state.
  const has=(o,...fields)=>!!o && fields.every(f=>typeof o[f]==='string' && o[f].length>0);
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
  const questions=(snapshot.questions||[]).map(q=>row('Team question','Awaiting your answer',pairs([['Team',q.teamId],['Question ID',q.id],...(q.question===undefined?[]:[['Question',q.question]])])+line(q.question===undefined?'Question text is hidden. Ask the team lead about this question and answer through the team workflow.':'Answer through the team workflow.'),true)).join('');
  const pending=snapshot.capabilities.doorway?snapshot.jobs.filter(j=>j.source==='local'&&j.status==='pending'):[];
  return boardTitle+'<div class="board-spread"><div class="board-work"><section class="priority"><h2>Needs you</h2>'+questions+
    (snapshot.capabilities.doorway?(pending.length?pending.map(j=>row(j.profile,'Pending local review',pairs([['Job',j.id]])+btn('Open Cloud Doorway','nav','','data-page="door"'),true)).join(''):line('No jobs are waiting for local review.')):line('Cloud Doorway is not available in this Relay runtime.'))+
    '</section><section aria-label="Relay teams"><h2>Teams</h2>'+teams+'</section></div><section class="activity"><h2>Conversations</h2>'+
    (snapshot.capabilities.conversations?line(snapshot.conversations.length?'Browse the recorded thread status by team.':'No thread activity is recorded.')+btn('Open conversations','nav','','data-page="threads"'):line('Thread metadata is unavailable.'))+'</section></div>'+releaseSection()+wave;
}
function trace(){
  if(!snapshot.capabilities.teamBoard || !snapshot.tasks) return title('Run Trace')+line('Run metadata is not available in this Relay runtime.');
  const run=snapshot.teams.find(t=>t.id===selectedRun)||snapshot.teams[0];
  if(!run) return title('Run Trace')+line('No runs are recorded.');
  const tasks=snapshot.tasks.filter(t=>t.teamId===run.id);
  const task=tasks.find(t=>t.id===selectedTask)||tasks[0];
  const picker='<label class="field selectfield">Run<select id="run-picker">'+snapshot.teams.map((t,i)=>'<option value="'+i+'" '+(t===run?'selected':'')+'>'+esc(t.name)+' · '+esc(t.id)+'</option>').join('')+'</select></label>';
  const list=tasks.map((t,i)=>'<button type="button" class="trace-task" data-act="trace-task" data-row="'+i+'" aria-pressed="'+(t===task)+'"><strong>'+esc(t.participant)+'</strong>'+state(t.status)+'</button>').join('');
  const detail=task?'<section class="trace-detail" aria-label="Selected task"><h2>Selected task</h2>'+pairs([['Assignment',task.id],['Participant',task.participant],['Status',task.status.replaceAll('_',' ')],['Updated',new Date(task.updatedAt*1000).toLocaleString()],['Depends on',task.dependencies.join(', ')||'None recorded']])+'</section>':'';
  return title('Run Trace')+picker+'<p class="trace-run">'+esc(run.name)+' '+state(run.status)+'</p><div class="trace-layout"><section aria-label="Run tasks"><h2>Tasks</h2>'+(list||line(snapshot.tasks.length>=200?'No tasks for this run are in the displayed records.':'No tasks are recorded for this run.'))+(snapshot.tasks.length>=200?line('Only the 200 most recently updated assignments are shown across runs.'): '')+'</section>'+detail+'</div>';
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
    : ({board,trace,threads:conversations,keys:apiKeys,door:doorway,chat:chatView,terminal:terminalView}[page])()+controls;
  if(!notice) document.querySelector('#toast').textContent='';
  syncWave();
  paintThread();
  paintTerminal();
  paintChat();
}
function terminalView(){
  const attached=termAttach?'Attached to pid '+termAttach.pid+' · '+esc(termAttach.sid):'Not attached';
  return title('Terminal')+line('View an existing live session started by the local session service. Attaching never starts a process. Detach leaves the session running. Exit ends it. Structured chat unavailable: no documented same-session binding for this harness.')+
    '<div class="actions">'+btn('Refresh sessions','term-refresh','quiet')+
    btn('Detach','term-detach','quiet',termAttach?'':'disabled')+btn('Exit session','term-exit','danger',termAttach?'':'disabled')+'</div>'+
    '<p role="status">'+attached+'</p><section id="term-list" aria-label="Live sessions"></section>'+
    '<section id="term-box" class="terminal-box" aria-label="Terminal output"></section>';
}
async function loadTermSessions(){
  if(termLoading||termSessions!==null) return;
  termLoading=true;
  try{const r=await api('terminal/sessions');termSessions=Array.isArray(r.sessions)?r.sessions:[];}
  catch(e){termSessions=[];if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();return;}}
  finally{termLoading=false;}
  paintTerminal();
}
function paintTerminal(){
  if(page!=='terminal'||!out.querySelector('#term-box')) return;
  const listNode=out.querySelector('#term-list');
  if(termSessions===null){void loadTermSessions();}
  else if(listNode){
    // Session fields are escaped here; PTY output itself only ever goes to term.write.
    listNode.innerHTML=termSessions.length?termSessions.map(s=>'<div class="term-session"><span>'+esc(s.agentId)+' · pid '+esc(s.pid)+' · '+(s.alive?'live':'exited')+' · '+esc(s.cwd)+' · views: '+esc((Array.isArray(s.availableViews)?s.availableViews.filter(v=>typeof v==='string'):[]).join(', ')||'terminal')+'</span><button type="button" class="btn" data-act="term-attach" data-sid="'+esc(s.sessionId)+'" '+(s.alive?'':'disabled')+'>Attach</button>'+(termConflict===s.sessionId?'<button type="button" class="btn" data-act="term-attach" data-sid="'+esc(s.sessionId)+'" data-takeover="1">Take over</button><span>Another writer is attached.</span>':'')+'</div>').join(''):'No live sessions. Start the session service and a session locally first.';
  }
  const box=out.querySelector('#term-box');
  if(!termAttach){stopTerm();return;}
  if(typeof Terminal==='undefined'){box.textContent='Terminal renderer unavailable.';return;}
  if(termObj&&(termEl!==box||!document.contains(termEl))) stopTerm();
  if(termObj) return;
  const term=new Terminal({scrollback:1000,convertEol:false,allowProposedApi:false});
  termObj=term;termEl=box;term.open(box);
  const sid=termAttach.sid, aid=termAttach.attachId;
  term.onData(data=>{if(termAttach&&termAttach.attachId===aid) void api('terminal/sessions/'+encodeURIComponent(sid)+'/input','POST',{attachId:aid,data}).catch(e=>{if(e.status===403){stopTerm();termAttach=null;render();}});});
  const sendResize=()=>{if(termAttach&&termAttach.attachId===aid) void api('terminal/sessions/'+encodeURIComponent(sid)+'/resize','POST',{attachId:aid,rows:term.rows,cols:term.cols}).catch(()=>{});};
  term.onResize(sendResize);
  termResizeFn=sendResize;addEventListener('resize',sendResize);
  sendResize();
  termCursor=0;
  const poll=async()=>{
    if(!termAttach||termAttach.attachId!==aid) return;
    try{
      const r=await api('terminal/sessions/'+encodeURIComponent(sid)+'/output?attachId='+encodeURIComponent(aid)+'&cursor='+termCursor+'&limit=8192');
      if(typeof r.data==='string'&&r.data) term.write(r.data);
      if(typeof r.cursor==='number') termCursor=r.cursor;
      if(r.alive===false){stopTerm();termAttach=null;termSessions=null;render();}
    }catch(e){ if(e.status===403){stopTerm();termAttach=null;render();} }
  };
  termTimer=setInterval(poll,400); void poll();
}
function boundedText(value,max){
  const s=typeof value==='string'?value:String(value??'');
  return s.length>max?s.slice(0,max)+'…':s;
}
function saveChatSessionId(id){try{if(typeof sessionStorage!=='undefined'&&id) sessionStorage.setItem('relayConsoleChatSession',id);}catch(e){}}
function clearChatSessionId(){try{if(typeof sessionStorage!=='undefined') sessionStorage.removeItem('relayConsoleChatSession');}catch(e){}}
function storedChatSessionId(){try{return typeof sessionStorage!=='undefined'?sessionStorage.getItem('relayConsoleChatSession'):null;}catch(e){return null;}}
function chatView(){
  const options=chatAgents===null?'<option value="">Loading agents…</option>':
    chatAgents.length?chatAgents.map(a=>'<option value="'+esc(a.agentId)+'">'+esc(a.agentId)+(a.chatConfigured?' · ACP configured':'')+'</option>').join(''):
    '<option value="">No configured local agents</option>';
  const fallback=chatFallback?'<div class="chat-fallback" role="status"><strong>Terminal-only fallback</strong><p>'+esc(chatFallback.why||'Structured chat is not verified for this agent.')+'</p><p class="muted">Reason: '+esc(chatFallback.reason||'chat_not_verified')+'</p><button type="button" class="btn" data-act="nav" data-page="terminal">Open Terminal view</button></div>':'';
  const panel=chatSession?chatPanelHtml():'<p class="muted live-notice">No chat session open. Start one or resume a live session. A session accepts one prompt turn.</p>';
  return title('Chat')+line('Structured chat streams ACP events only. It never reads terminal output.')+fallback+
    '<section class="chat-start" aria-label="Start chat session"><form id="chat-start-form" class="chat-form">'+
    '<label class="field">Configured agent<select id="chat-agent" name="agentId">'+options+'</select></label>'+
    '<label class="field">Workspace path<input type="text" id="chat-cwd" name="cwd" required autocomplete="off" spellcheck="false" placeholder="/absolute/workspace"></label>'+
    '<div class="actions"><button class="btn primary" type="submit"'+(chatStarting||chatAgentsLoading||!(chatAgents&&chatAgents.length)?' disabled':'')+'>Start chat session</button>'+
    '<button type="button" class="btn quiet" data-act="chat-pref-chat">Prefer chat</button>'+
    '<button type="button" class="btn quiet" data-act="chat-pref-terminal">Prefer terminal</button></div></form>'+
    '<p class="muted" id="chat-pref-note" role="status"></p></section>'+
    '<section id="chat-live" class="chat-live" aria-label="Live chat sessions"><h2>Live chat sessions</h2><div id="chat-sessions-list"></div></section>'+panel;
}
function chatPanelHtml(){
  const sid=text(chatSession?.sessionId), agent=text(chatSession?.agentId);
  const active=chatStatus==='running'||chatStatus==='starting';
  const canSend=!chatTurn&&!chatSending&&chatStatus==='idle';
  return '<section id="chat-panel" class="chat-panel" aria-label="Structured chat">'+
    '<header class="between chat-head"><div><h2>Chat session</h2><p class="muted">'+esc(agent)+' · '+esc(sid)+'</p></div>'+
    '<div class="actions chat-actions"><button type="button" class="btn" data-act="chat-cancel" id="chat-cancel"'+(active?'':' disabled')+'>Cancel turn</button>'+
    '<button type="button" class="btn danger" data-act="chat-close">Close session</button></div></header>'+
    '<p id="chat-status" class="chat-status" role="status" aria-live="polite"></p>'+
    '<ol id="chat-messages" class="chat-messages" aria-live="polite" aria-relevant="additions text"></ol>'+
    '<section id="chat-permissions" class="chat-permissions" aria-label="Owner permission decisions" aria-live="polite"></section>'+
    '<form id="chat-prompt-form" class="chat-compose"><label class="field">Message<input type="text" id="chat-prompt" name="text" required maxlength="8192" autocomplete="off" placeholder="One prompt turn"></label>'+
    '<button class="btn primary" type="submit" id="chat-send"'+(canSend?'':' disabled')+'>Send</button></form></section>';
}
function chatRenderMessages(list,prompt,events){
  if(!list) return;
  list.replaceChildren();
  if(typeof prompt==='string'&&prompt){
    const li=document.createElement('li');li.className='chat-message user';
    const who=document.createElement('strong');who.textContent='You';
    const body=document.createElement('p');body.className='chat-text';body.textContent=prompt;
    li.append(who,body);list.append(li);
  }
  let assistant=null;
  for(const ev of events||[]){
    if(!ev||typeof ev!=='object') continue;
    if(ev.kind==='text'&&typeof ev.text==='string'){
      if(!assistant){
        const li=document.createElement('li');li.className='chat-message assistant';
        const who=document.createElement('strong');who.textContent='Assistant';
        const body=document.createElement('p');body.className='chat-text';
        li.append(who,body);list.append(li);
        assistant={node:body,text:''};
      }
      assistant.text+=ev.text;assistant.node.textContent=assistant.text;
    } else if(ev.kind==='tool'){
      assistant=null;
      const li=document.createElement('li');li.className='chat-message tool';
      const details=document.createElement('details');details.className='tool-call';
      const summary=document.createElement('summary');
      const title=boundedText(ev.title,120)||'Tool call';
      const status=boundedText(ev.status,40)||'update';
      summary.textContent=title+' · '+status;
      const body=document.createElement('div');body.className='tool-meta';
      const idLine=document.createElement('code');idLine.textContent='Tool call: '+(boundedText(ev.toolCallId,160)||'unknown');
      const statusLine=document.createElement('p');statusLine.textContent='Status: '+status;
      body.append(idLine,statusLine);details.append(summary,body);li.append(details);list.append(li);
    }
  }
  if(!list.childElementCount){
    const li=document.createElement('li');li.className='muted chat-empty';li.textContent='No messages yet.';
    list.append(li);
  }
}
function chatRenderPermissions(container,decisions){
  if(!container) return;
  container.replaceChildren();
  const list=Array.isArray(decisions)?decisions:[];
  if(!list.length){const p=document.createElement('p');p.className='muted chat-empty';p.textContent='No permission requests for this session.';container.append(p);return;}
  for(const d of list){
    if(!d||typeof d!=='object') continue;
    const card=document.createElement('div');card.className='permission-card '+text(d.status);
    const heading=document.createElement('strong');
    const tool=text(d.toolCall?.title)||text(d.toolCall?.toolCallId)||'tool request';
    heading.textContent='Owner permission decision: '+boundedText(tool,120);
    const status=document.createElement('p');status.className='muted';
    status.textContent='Status: '+boundedText(text(d.status)||'pending',40)+(d.selectedOptionId?' · chosen '+boundedText(text(d.selectedOptionId),80):'');
    card.append(heading,status);
    if(d.status==='pending'){
      const note=document.createElement('p');note.textContent='Choose one offered option. Relay never infers approval from chat text.';
      const actions=document.createElement('div');actions.className='actions';
      for(const option of Array.isArray(d.options)?d.options:[]){
        if(!option||typeof option.optionId!=='string') continue;
        const btn=document.createElement('button');btn.type='button';
        btn.className='btn '+(text(option.kind).startsWith('allow')?'primary':'danger');
        btn.dataset.act='chat-answer';btn.dataset.decision=text(d.decisionId);btn.dataset.option=option.optionId;
        btn.textContent=boundedText(text(option.name)||option.optionId,80);
        actions.append(btn);
      }
      card.append(note,actions);
    }
    container.append(card);
  }
}
function chatRenderSessionList(container){
  if(!container) return;
  container.replaceChildren();
  if(chatSessionList===null||chatSessionLoading){container.textContent='Loading live chat sessions…';return;}
  const list=Array.isArray(chatSessionList)?chatSessionList:[];
  if(!list.length){container.textContent='No live chat sessions. Start one above.';return;}
  for(const s of list){
    if(!s||typeof s.sessionId!=='string') continue;
    const row=document.createElement('div');row.className='chat-session-row';
    const label=document.createElement('span');
    label.textContent=(text(s.agentId)||'agent')+' · pid '+text(String(s.pid??''))+' · '+(s.alive?'live':text(s.state)||'closed');
    const btn=document.createElement('button');btn.type='button';btn.className='btn';
    btn.dataset.act='chat-resume';btn.dataset.sid=s.sessionId;
    btn.textContent=chatSession&&chatSession.sessionId===s.sessionId?'Reconnect':'Resume';
    if(s.alive!==true) btn.disabled=true;
    row.append(label,btn);container.append(row);
  }
}
function paintChat(){
  if(page!=='chat') return;
  if(chatAgents===null&&!chatAgentsLoading) void loadChatAgents();
  if(chatSessionList===null&&!chatSessionLoading) void loadChatSessions();
  const sessionsNode=out.querySelector('#chat-sessions-list');
  if(sessionsNode) chatRenderSessionList(sessionsNode);
  const prefNote=out.querySelector('#chat-pref-note');
  if(prefNote){
    const picker=out.querySelector('#chat-agent');
    const id=picker?.value||chatAgents?.[0]?.agentId||'';
    const entry=(chatAgents||[]).find(a=>a&&a.agentId===id);
    prefNote.textContent=entry?(entry.storedView?'Remembered view: '+entry.storedView+'. ':'No remembered view. ')+'Now: '+text(entry.decision?.view||'terminal')+' ('+text(entry.decision?.reason||'unknown')+').':'Select a configured local agent.';
  }
  const panel=out.querySelector('#chat-panel');
  if(!panel) return;
  const status=out.querySelector('#chat-status');
  if(status){
    const base={idle:'Ready for one prompt turn.',starting:'Starting turn…',running:'Streaming ACP events…',completed:'Turn completed.',cancelled:'Turn cancelled.',failed:'Turn failed.'}[chatStatus]||('Status: '+chatStatus);
    const detail=chatOutcome?(chatOutcome.stopReason?' Stop reason: '+chatOutcome.stopReason+'.':chatOutcome.reason?' Reason: '+chatOutcome.reason+'.':''):'';
    status.textContent=base+detail+(chatTurn&&chatStatus!=='idle'?' Start a new chat session for another turn.':'');
  }
  const cancel=out.querySelector('#chat-cancel');
  if(cancel) cancel.disabled=!(chatStatus==='running'||chatStatus==='starting');
  const send=out.querySelector('#chat-send');
  if(send) send.disabled=!!(chatTurn||chatSending||chatStatus!=='idle');
  const messages=out.querySelector('#chat-messages');
  if(messages) chatRenderMessages(messages,text(chatTurn?.prompt),chatEvents);
  const perms=out.querySelector('#chat-permissions');
  if(perms) chatRenderPermissions(perms,chatPermissions);
}
async function loadChatAgents(force=false){
  if(chatAgentsLoading||(!force&&chatAgents!==null)) return;
  chatAgentsLoading=true;
  const first=chatAgents===null;
  try{const r=await api('chat/agents');chatAgents=Array.isArray(r.agents)?r.agents:[];}
  catch(e){chatAgents=[];if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();return;}}
  finally{chatAgentsLoading=false;}
  if(page==='chat'){if(first) render();else paintChat();}
}
async function loadChatSessions(){
  if(chatSessionLoading||chatSessionList!==null) return;
  chatSessionLoading=true;
  try{const r=await api('chat/sessions');chatSessionList=Array.isArray(r.sessions)?r.sessions:[];}
  catch(e){chatSessionList=[];if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();return;}}
  finally{chatSessionLoading=false;}
  if(page==='chat') paintChat();
}
async function startChat(form){
  if(chatStarting||chatSending) return;
  const data=new FormData(form);
  const agentId=text(data.get('agentId')).trim(), cwd=text(data.get('cwd')).trim();
  if(!agentId||!cwd) return;
  chatStarting=true;chatFallback=null;paintChat();
  try{
    const r=await api('chat/sessions','POST',{agentId,cwd});
    if(!r?.session?.sessionId) throw new Error('bad-start');
    chatSession=r.session;chatTurn=null;chatEvents=[];chatCursor=0;chatStatus='idle';chatOutcome=null;chatStats=null;chatPermissions=[];chatFallback=null;chatSessionList=null;
    saveChatSessionId(chatSession.sessionId);
    publishNotice('Chat session started with view '+text(r.view)+'.');
  }catch(e){
    if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';}
    else if(e.status===409&&e.data&&['chat_not_verified','terminal_view_preferred','view_unavailable'].includes(e.data.error)){
      chatFallback={view:e.data.view||'terminal',reason:e.data.reason||e.data.error,why:text(e.data.why),availableViews:Array.isArray(e.data.availableViews)?e.data.availableViews:['terminal']};
      stopChatPoll();chatSession=null;chatTurn=null;chatEvents=[];chatPermissions=[];chatStatus='idle';clearChatSessionId();publishNotice('');
    } else publishNotice('Chat session could not start.');
  }finally{
    chatStarting=false;
    if(page==='chat'){ if(chatFallback) render(); else paintChat(); }
  }
}
async function resumeChatSession(sid){
  if(!sid) return;
  stopChatPoll();
  try{
    const r=await api('chat/sessions/'+encodeURIComponent(sid)+'/events?cursor=0');
    if(!r||!r.session||typeof r.session.sessionId!=='string') throw new Error('bad-events');
    chatSession=r.session;chatTurn=r.turn||null;chatEvents=Array.isArray(r.events)?r.events.slice():[];
    chatCursor=typeof r.cursor==='number'?r.cursor:0;chatStatus=typeof r.status==='string'?r.status:'idle';
    chatOutcome=r.outcome??null;chatStats=r.stats??null;chatFallback=null;chatPermissions=[];
    saveChatSessionId(chatSession.sessionId);publishNotice('Reconnected to the existing chat session.');
    render();void loadChatPermissions();
    if(chatStatus==='running'||chatStatus==='starting') startChatPoll();
  }catch(e){
    if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();}
    else if(e.status===404){publishNotice('Chat session not found.');}
    else publishNotice('Chat session could not be reconnected.');
  }
}
function startChatPoll(){
  stopChatPoll();
  const sid=chatSession?.sessionId;if(!sid) return;
  const tick=async()=>{
    chatPollTimer=0;
    if(!chatSession||chatSession.sessionId!==sid||page!=='chat') return;
    try{
      const r=await api('chat/sessions/'+encodeURIComponent(sid)+'/events?cursor='+chatCursor);
      if(!chatSession||chatSession.sessionId!==sid) return;
      if(r?.session) chatSession={...chatSession,...r.session};
      if(r?.turn) chatTurn=r.turn;
      if(typeof r?.status==='string') chatStatus=r.status;
      chatOutcome=r?.outcome??null;chatStats=r?.stats??null;
      if(Array.isArray(r?.events)){
        for(const ev of r.events){if(ev&&Number.isInteger(ev.seq)&&ev.seq>chatCursor){chatEvents.push(ev);chatCursor=ev.seq;}}
      }
      if(typeof r?.cursor==='number'&&r.cursor>chatCursor) chatCursor=r.cursor;
      paintChat();void loadChatPermissions();
      if(chatStatus==='running'||chatStatus==='starting') chatPollTimer=setTimeout(tick,350);
    }catch(e){
      if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();return;}
      if(chatSession&&chatSession.sessionId===sid) chatPollTimer=setTimeout(tick,800);
    }
  };
  chatPollTimer=setTimeout(tick,0);
}
async function loadChatPermissions(){
  const sid=chatSession?.sessionId;if(!sid) return;
  try{
    const r=await api('chat/sessions/'+encodeURIComponent(sid)+'/permissions');
    if(!chatSession||chatSession.sessionId!==sid) return;
    if(Array.isArray(r.decisions)){chatPermissions=r.decisions;paintChat();}
  }catch(e){if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();}}
}
function chatIdempotencyKey(){
  try{if(typeof crypto!=='undefined'&&typeof crypto.randomUUID==='function') return crypto.randomUUID();}catch(e){}
  return 'turn-'+Date.now()+'-'+Math.random().toString(16).slice(2);
}
async function submitChat(form){
  if(!chatSession||chatSending||chatTurn) return;
  const input=form.elements?.text;
  const value=text(input?.value).trim();
  if(!value) return;
  const sid=chatSession.sessionId;
  chatSending=true;paintChat();
  try{
    const r=await api('chat/sessions/'+encodeURIComponent(sid)+'/turn','POST',{text:value,idempotencyKey:chatIdempotencyKey()});
    if(!r?.turn) throw new Error('bad-turn');
    chatTurn=r.turn;chatStatus=text(r.turn.status)||'running';chatEvents=[];chatCursor=0;chatOutcome=null;chatStats=null;
    if(input) input.value='';publishNotice('');startChatPoll();void loadChatPermissions();
  }catch(e){
    if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';}
    else if(e.status===409) publishNotice('This session already used its one prompt turn. Start a new chat session.');
    else if(e.status===400) publishNotice('Enter a message up to 8192 bytes.');
    else publishNotice('Prompt was not sent.');
  }finally{chatSending=false;if(page==='chat') paintChat();}
}
async function cancelChat(){
  if(!chatSession) return;
  const sid=chatSession.sessionId;
  try{const r=await api('chat/sessions/'+encodeURIComponent(sid)+'/cancel','POST',{});publishNotice(r.cancelRequested?'Cancel requested.':'Turn already finished.');}
  catch(e){if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();return;}publishNotice('Cancel was not confirmed.');}
  if(chatSession&&chatSession.sessionId===sid&&(chatStatus==='running'||chatStatus==='starting')&&!chatPollTimer) startChatPoll();
  if(page==='chat') paintChat();
}
async function closeChat(){
  const sid=chatSession?.sessionId;if(!sid) return;
  stopChatPoll();
  try{await api('chat/sessions/'+encodeURIComponent(sid)+'/close','POST',{});publishNotice('Chat session closed. The process was reaped.');}
  catch(e){if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();return;}publishNotice('Close was not confirmed.');}
  chatSession=null;chatTurn=null;chatEvents=[];chatCursor=0;chatStatus='idle';chatOutcome=null;chatStats=null;chatPermissions=[];chatSessionList=null;clearChatSessionId();
  if(page==='chat') render();
}
async function answerPermission(decisionId,optionId){
  if(!chatSession||!decisionId||!optionId) return;
  const sid=chatSession.sessionId;
  try{
    const r=await api('chat/sessions/'+encodeURIComponent(sid)+'/permissions/answer','POST',{decisionId,optionId});
    publishNotice('Permission decision saved: '+text(r.decision?.selectedOptionId||optionId)+'.');
    await loadChatPermissions();
  }catch(e){
    if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();return;}
    if(e.status===409){publishNotice('This permission request is no longer pending.');await loadChatPermissions();}
    else publishNotice('Permission decision was not accepted.');
  }
}
async function setChatPreference(view){
  if(chatPrefBusy) return;
  const picker=out.querySelector('#chat-agent');
  const agentId=picker?.value||chatAgents?.[0]?.agentId||'';
  if(!agentId) return;
  chatPrefBusy=true;
  try{await api('chat/preference','POST',{agentId,view});publishNotice('Remembered '+view+' view for '+agentId+'.');await loadChatAgents(true);}
  catch(e){if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';render();return;}
    publishNotice(e.status===503?'View preference could not be saved. Repair or remove the preference file.':'View preference not saved.');}
  finally{chatPrefBusy=false;if(page==='chat') paintChat();}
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
function showKey(key){
  clearDialog();
  dialog.innerHTML='<h2 id="dialogtitle">Save the connector key now</h2><p>Relay will not show this secret again. Copy it only to your trusted connector.</p>'+
    '<label class="field live-notice">One-time connector secret<input type="text" id="revealed-key" readonly autocomplete="off" spellcheck="false"></label><div class="actions">'+btn('Done','close')+'</div>';
  dialog.querySelector('#revealed-key').value=key;
  dialog.showModal();
}
async function commit(form){
  if(!action || !session || busy || loading || !snapshot) return;
  const generation=sessionGeneration;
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
  if(act==='nav' && Object.hasOwn(views,p)){clearThread();page=p;if(p==='threads'){selectedTeam=null;selectedThread=null;selectedThreadTeam=null;}render();nav.querySelector('[aria-current=page]')?.focus();return;}
  if(act==='refresh'){publishNotice('');await refresh();return;}
  if(act==='disconnect'){
    const generation=sessionGeneration;
    busy=true;render();
    try{await api('session','DELETE');if(generation!==sessionGeneration)return;signedOut();connectionError='';}
    catch(e){if(generation!==sessionGeneration)return;signedOut();connectionError=e.status===401?'':'Local view cleared, but server session termination was not confirmed.';}
    publishNotice('');render();
    return;
  }
  if(act==='trace-task'){const run=snapshot.teams.find(t=>t.id===selectedRun)||snapshot.teams[0];selectedTask=snapshot.tasks.filter(t=>t.teamId===run?.id)[Number(r)]?.id||null;render();out.querySelector('.trace-task[aria-pressed=true]')?.focus();return;}
  if(act==='term-refresh'){termSessions=null;render();return;}
  if(act==='term-attach'&&b.dataset.sid){
    const sid=b.dataset.sid;
    try{
      const r=await api('terminal/sessions/'+encodeURIComponent(sid)+'/attach','POST',{takeover:b.dataset.takeover==='1'});
      if(typeof r.attachId!=='string'||!r.attachId) throw new Error('bad-attach');
      stopTerm();termAttach={sid,attachId:r.attachId,pid:r.pid};termConflict='';termCursor=0;publishNotice('Attached.');
    }catch(e){ if(e.status===409){termConflict=sid;publishNotice('Another writer is attached. Take over only if that viewer is gone.');} else if(e.status===401){signedOut();connectionError='Session expired. Enter a new one-time launch code.';} else publishNotice('Attach failed.'); }
    render();return;
  }
  if(act==='term-detach'&&termAttach){
    const a=termAttach;stopTerm();termAttach=null;
    try{await api('terminal/sessions/'+encodeURIComponent(a.sid)+'/detach','POST',{attachId:a.attachId});publishNotice('Detached. The session keeps running.');}catch(e){publishNotice('Detach was not confirmed.');}
    render();return;
  }
  if(act==='term-exit'&&termAttach){
    const a=termAttach;stopTerm();termAttach=null;termSessions=null;
    try{await api('terminal/sessions/'+encodeURIComponent(a.sid)+'/exit','POST',{attachId:a.attachId});publishNotice('Session exited.');}catch(e){publishNotice('Exit was not confirmed.');}
    render();return;
  }
  if(act==='chat-pref-chat'){await setChatPreference('chat');return;}
  if(act==='chat-pref-terminal'){await setChatPreference('terminal');return;}
  if(act==='chat-resume'&&b.dataset.sid){await resumeChatSession(b.dataset.sid);return;}
  if(act==='chat-cancel'){await cancelChat();return;}
  if(act==='chat-close'){await closeChat();return;}
  if(act==='chat-answer'&&b.dataset.decision&&b.dataset.option){await answerPermission(b.dataset.decision,b.dataset.option);return;}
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
  if(e.target.id==='chat-agent'){if(page==='chat') paintChat();return;}
  if(!snapshot) return;
  if(e.target.id==='run-picker'){selectedRun=snapshot.teams[Number(e.target.value)]?.id||null;selectedTask=null;render();out.querySelector('#run-picker')?.focus();return;}
  if(e.target.id!=='thread-picker') return;
  const item=snapshot.conversations.filter(c=>!selectedTeam||c.teamId===selectedTeam)[Number(e.target.value)];
  if(!item) return;
  clearThread();selectedThread=item.id;selectedThreadTeam=item.teamId; render(); out.querySelector('#thread-picker')?.focus();
});
document.addEventListener('submit',async ev=>{
  const form=ev.target;
  if(!['connect-form','action-form','chat-start-form','chat-prompt-form'].includes(form.id)) return;
  ev.preventDefault();
  if(form.id==='action-form'){await commit(form);return;}
  if(form.id==='chat-start-form'){await startChat(form);return;}
  if(form.id==='chat-prompt-form'){await submitChat(form);return;}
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
dialog.addEventListener('cancel',ev=>{ev.preventDefault();if(!busy)clearDialog();});
document.addEventListener('keydown',ev=>{
  if(ev.key!=='Escape'||page!=='chat') return;
  const open=typeof out.querySelectorAll==='function'?Array.from(out.querySelectorAll('#chat-panel details[open]')):[];
  if(!open.length) return;
  for(const details of open){
    if(details) details.open=false;
    const summary=details?.querySelector?.('summary');
    if(summary&&typeof summary.focus==='function') summary.focus();
  }
  if(typeof ev.preventDefault==='function') ev.preventDefault();
});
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
