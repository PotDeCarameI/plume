// Test de bout en bout : mire -> plume.exe -> WebRTC -> Chrome headless.
// node tests/e2e/run.mjs <plume.exe> [--fixe] [--qualite N] [--duree S] [--spectateurs N] [--lien KBPS[,KBPS2]] [--son [--brut]] [--puis TITRE [--rafale]] [--pause] [--capture PAGE.png]
// --son : partage le son de la mire pendant qu'une autre appli emet a 3000 Hz, qui ne doit pas s'entendre.
// --lien : simule un spectateur distant (adresses locales injoignables, seule l'adresse publique passe) avec un acces limite (KBPS, puis KBPS2 a mi-parcours) via un relais UDP.
import dgram from 'node:dgram';
import net from 'node:net';
import {spawn} from 'node:child_process';
import {mkdtempSync,rmSync,writeFileSync} from 'node:fs';
import {tmpdir,networkInterfaces} from 'node:os';
import {join,resolve,dirname} from 'node:path';
import {fileURLToPath,pathToFileURL} from 'node:url';
const a=process.argv.slice(2),opt=(n,d)=>a.includes(n)?a[a.indexOf(n)+1]:d;
const here=dirname(fileURLToPath(import.meta.url)),sleep=t=>new Promise(r=>setTimeout(r,t));
const chrome=process.env.CHROME||'C:/Program Files/Google/Chrome/Application/chrome.exe';
const RELAIS=9787,ip=Object.values(networkInterfaces()).flat().find(i=>i.family==='IPv4'&&!i.internal)?.address,fixe=a.includes('--fixe'),duree=+opt('--duree',15),nb=+opt('--spectateurs',1),kids=[],dirs=[];
async function browser(url,headless,plus=[]){
  const dir=mkdtempSync(join(tmpdir(),'plume-e2e-'));dirs.push(dir);
  const k=spawn(chrome,[`--user-data-dir=${dir}`,'--no-first-run','--no-default-browser-check','--remote-debugging-pipe','--disable-background-timer-throttling','--disable-backgrounding-occluded-windows','--disable-renderer-backgrounding','--disable-features=CalculateNativeWinOcclusion',...plus,...(headless?['--headless=new','--mute-audio','--window-size=1300,760']:['--window-size=1296,758','--window-position=40,40']),...(headless?[url]:[`--app=${url}`])],{stdio:['ignore','ignore','ignore','pipe','pipe']});
  kids.push(k);
  // Protocole DevTools par pipe : messages JSON separes par un octet nul.
  let id=0,buf='',sessionId;const w={};
  k.stdio[4].on('data',d=>{buf+=d;const p=buf.split('\0');buf=p.pop();for(const t of p){const m=JSON.parse(t);if(m.id)w[m.id]?.(m)}});
  const send=(method,params={})=>new Promise((ok,ko)=>{const i=++id;w[i]=m=>m.error?ko(Error(m.error.message)):ok(m.result);k.stdio[3].write(JSON.stringify({id:i,method,params,sessionId})+'\0')});
  let t;for(let i=0;i<100&&!t;i++){await sleep(100);t=(await send('Target.getTargets')).targetInfos.find(x=>x.type==='page'&&x.url.startsWith(url.split('#')[0]))}
  if(!t)throw Error('page introuvable');
  sessionId=(await send('Target.attachToTarget',{targetId:t.targetId,flatten:true})).sessionId;
  const ev=async (expression,userGesture=false)=>{const r=await send('Runtime.evaluate',{expression,userGesture,awaitPromise:true,returnByValue:true});if(r.exceptionDetails)throw Error(JSON.stringify(r.exceptionDetails));return r.result.value};
  ev.photo=async f=>writeFileSync(f,Buffer.from((await send('Page.captureScreenshot',{format:'png'})).data,'base64'));
  return ev;
}
// Relais : TCP recopie en rendant les adresses locales de la reponse SDP injoignables, UDP bride avec file de 200 ms + 15 ms de delai.
async function lien(url){
  const u=new URL(url),P=8787;u.port=P;const Q=RELAIS,rates=opt('--lien').split(',').map(Number);let rate=rates[0];
  if(rates[1])setTimeout(()=>{rate=rates[1]},duree*500);
  net.createServer(c=>{const h=net.connect(P,u.hostname);c.on('error',()=>{});h.on('error',()=>{});c.pipe(h);h.on('data',d=>c.write(Buffer.from(d.toString('latin1').replaceAll(' '+P+' typ',' 1009 typ'),'latin1')));h.on('end',()=>c.end())}).listen(Q,'0.0.0.0');
  const up=dgram.createSocket('udp4'),down=dgram.createSocket('udp4');let peer,free=0;
  down.on('message',(m,r)=>{peer=r;setTimeout(()=>up.send(m,P,u.hostname),15)});
  up.on('message',m=>{const now=performance.now();if(free-now>200)return;free=Math.max(free,now)+m.length*8/rate;setTimeout(()=>peer&&down.send(m,peer.port,peer.address),free-now+15)});
  down.bind(Q,'0.0.0.0');u.port=Q;return u.href;
}
const ecoute=`(async()=>{
 const etat=()=>({boutonSon:!$('on').hidden,muet:v.muted,volume:v.volume,ampli:amp?amp.gain.gain.value:0,reglage:!$('snd').hidden}),avant=etat();
 if(!$('on').hidden)$('on').click();await new Promise(r=>setTimeout(r,300));const apres=etat();
 const A=new AudioContext();await A.resume();const sp=A.createChannelSplitter(2);A.createMediaStreamSource(v.srcObject).connect(sp);
 const an=[0,1].map(i=>{const n=A.createAnalyser();n.fftSize=8192;n.smoothingTimeConstant=0;sp.connect(n,i);return n});
 await new Promise(r=>setTimeout(r,1500));
 const lire=an=>an.map(n=>{const d=new Float32Array(n.frequencyBinCount);n.getFloatFrequencyData(d);return Object.fromEntries([440,1320,3000].map(f=>{const b=Math.round(f*8192/A.sampleRate);return[f,Math.round(Math.max(...d.slice(b-2,b+3)))]}))}),db=lire(an);
 $('vol').value=300;$('vol').oninput({target:$('vol')});await new Promise(r=>setTimeout(r,300));const fort=etat();
 const n=amp.ctx.createAnalyser();n.fftSize=8192;n.smoothingTimeConstant=0;amp.lim.connect(n);await new Promise(r=>setTimeout(r,800));const amplifie=lire([n])[0];
 let s;(await pc.getStats()).forEach(q=>{if(q.type==='inbound-rtp'&&q.kind==='audio')s=q});
 $('vol').value=30;$('vol').oninput({target:$('vol')});const regle=etat();$('mute').click();const coupe=etat();$('mute').click();
 return {avant,apres,fort,amplifie,regle,coupe,gauche:db[0],droite:db[1],kbps:s&&Math.round(s.bytesReceived*8/1000/((s.timestamp-t0)/1000)),tamponMs:s&&Math.round(s.jitterBufferDelay/s.jitterBufferEmittedCount*1000),masque:s&&+(s.concealedSamples/s.totalSamplesReceived).toFixed(3)}})()`.replace('t0','(performance.timeOrigin)');
const probe=`(async()=>{const k=document.createElement('canvas'),W=k.width=v.videoWidth,H=k.height=v.videoHeight,x=k.getContext('2d',{willReadFrequently:true});
 const lat=[];let px;
 for(let n=0;n<40;n++){await new Promise(r=>{const t=setTimeout(r,300);v.requestVideoFrameCallback(()=>{clearTimeout(t);r()})});const now=Date.now()>>>0;x.drawImage(v,0,0);
  const at=(X,Y)=>[...x.getImageData(X|0,Y|0,1,1).data].slice(0,3);
  // La fenetre capturee a une barre de titre : on cherche la rangee de couleurs, puis on remonte d'une rangee.
  let y0=-1,y1=-1;for(let y=0;y<H;y+=2){const p=at(W/8,y);const red=p[0]>180&&p[1]<70&&p[2]<70;if(red&&y0<0)y0=y;if(!red&&y0>=0){y1=y;break}}
  if(y0<0)continue;const m=(y0+y1)/2,h=y1-y0;px=[1,3,5,7].map(i=>at(W*i/8,m));
  let t=0;for(let i=0;i<32;i++)t=t*2+(at((i+.5)*W/32,y0-h/2)[0]>127?1:0);lat.push(now-t)}
 let s;(await pc.getStats()).forEach(q=>{if(q.type==='inbound-rtp'&&q.kind==='video')s=q});
 lat.sort((a,b)=>a-b);
 return {etat:pc.connectionState,taille:W+'x'+H,latenceMs:{mediane:lat[lat.length>>1],p90:lat[Math.floor(lat.length*.9)]},couleurs:px,decodees:s.framesDecoded,perdues:s.framesDropped,paquetsPerdus:s.packetsLost,gels:s.freezeCount,decodeur:s.decoderImplementation}})()`;
let log='';const journal=()=>console.log(log.split('\n').filter(l=>l.startsWith('spect')||l.startsWith('log')||l.startsWith('err')).map(l=>l.trim()).join('\n'));
try{
  await browser(pathToFileURL(join(here,'mire.html')).href+(fixe?'#fixe':''),false,['--autoplay-policy=no-user-gesture-required']);
  if(a.includes('--son'))await browser(pathToFileURL(join(here,'mire.html')).href+'#parasite',false,['--autoplay-policy=no-user-gesture-required','--window-position=700,300']);await sleep(1500);
  const exe=resolve(a[0]);
  const host=spawn(exe,['--console','--titre',opt('--titre','Mire Plume'),'--qualite',opt('--qualite','2'),'--duree',String(duree+20),...(a.includes('--brut')?['--volume-brut']:[]),...['--pause','--rafale'].filter(o=>a.includes(o)),...(opt('--puis')?['--puis',opt('--puis')]:[]),...(a.includes('--son')?['--son']:[])],{env:{...process.env,...(opt('--lien')?{PLUME_WAN:'1',PLUME_PUBLIC:`${ip}:${RELAIS}`}:{})}});kids.push(host);host.stdout.on('data',d=>log+=d);
  let url;for(let i=0;i<50&&!url;i++){await sleep(100);url=log.match(/lien (\S+)/)?.[1]}
  if(opt('--lien'))url=await lien(url);
  const v=await Promise.all(Array.from({length:nb},()=>browser(url,true)));
  await sleep(duree*1000);
  for(const e of v)console.log(JSON.stringify(await e(fixe?probe.replace('n<40','n<3'):probe)));
  if(opt('--capture')){await v[0]('wake()');await sleep(400);await v[0].photo(opt('--capture'))}
  if(a.includes('--son'))for(const e of v)console.log(JSON.stringify(await e(ecoute,true)));
  if(opt('--image')){const b=await v[0](`(()=>{const k=document.createElement('canvas');k.width=v.videoWidth;k.height=v.videoHeight;k.getContext('2d').drawImage(v,0,0);return k.toDataURL('image/jpeg',.8).split(',')[1]})()`);writeFileSync(opt('--image'),Buffer.from(b,'base64'))}
  journal();
}catch(e){journal();console.error('ECHEC',e.message);process.exitCode=1}
finally{for(const k of kids)spawn('taskkill',['/pid',String(k.pid),'/t','/f'],{stdio:'ignore'});await sleep(1500);for(const d of dirs)try{rmSync(d,{recursive:true,force:true,maxRetries:5})}catch{}process.exit()}
