// Deterministic original Volna wave icon. Node built-ins only; no external assets.
import {mkdir,writeFile} from 'node:fs/promises';
import {deflateSync} from 'node:zlib';
import path from 'node:path';
import {fileURLToPath} from 'node:url';
const root=path.dirname(path.dirname(fileURLToPath(import.meta.url)));
const table=Array.from({length:256},(_,i)=>{let c=i;for(let j=0;j<8;j++)c=c&1?0xedb88320^(c>>>1):c>>>1;return c>>>0});
function chunk(type,data){const t=Buffer.from(type),b=Buffer.concat([t,data]);let c=0xffffffff;for(const x of b)c=table[(c^x)&255]^(c>>>8);const h=Buffer.alloc(4),crc=Buffer.alloc(4);h.writeUInt32BE(data.length);crc.writeUInt32BE((c^0xffffffff)>>>0);return Buffer.concat([h,b,crc])}
const curves=[[[3.5,8.5],[6,4.5],[9,4.5],[12,8.5]],[[12,8.5],[15,12.5],[18,12.5],[20.5,8.5]],[[3.5,15.5],[6,11.5],[9,11.5],[12,15.5]],[[12,15.5],[15,19.5],[18,19.5],[20.5,15.5]]];
const lines=curves.flatMap(c=>Array.from({length:40},(_,i)=>{const point=t=>{const s=1-t;return [0,1].map(k=>s*s*s*c[0][k]+3*s*s*t*c[1][k]+3*s*t*t*c[2][k]+t*t*t*c[3][k])};return[point(i/40),point((i+1)/40)]}));
function distance(x,y,[a,b]){const dx=b[0]-a[0],dy=b[1]-a[1],t=Math.max(0,Math.min(1,((x-a[0])*dx+(y-a[1])*dy)/(dx*dx+dy*dy)));return Math.hypot(x-a[0]-t*dx,y-a[1]-t*dy)}
function png(size){const raw=Buffer.alloc(size*(size*4+1));for(let y=0;y<size;y++)for(let x=0;x<size;x++){const px=(x+.5)/size*24,py=(y+.5)/size*24;const corner=Math.hypot(Math.max(0,Math.abs(px-12)-8),Math.max(0,Math.abs(py-12)-8));const alpha=Math.max(0,Math.min(1,(4-corner)*size/24+.5));const d=Math.min(...lines.map(l=>distance(px,py,l)));const mix=Math.max(0,Math.min(1,(1.125-d)*size/24+.5));const p=y*(size*4+1)+1+x*4;raw[p]=Math.round(16+(141-16)*mix);raw[p+1]=Math.round(21+(228-21)*mix);raw[p+2]=Math.round(23+(200-23)*mix);raw[p+3]=Math.round(alpha*255)}const h=Buffer.alloc(13);h.writeUInt32BE(size,0);h.writeUInt32BE(size,4);h[8]=8;h[9]=6;return Buffer.concat([Buffer.from([137,80,78,71,13,10,26,10]),chunk('IHDR',h),chunk('IDAT',deflateSync(raw)),chunk('IEND',Buffer.alloc(0))])}
const sizes=[32,48,128,256],images=sizes.map(png),header=Buffer.alloc(6+16*sizes.length);header.writeUInt16LE(1,2);header.writeUInt16LE(sizes.length,4);let offset=header.length;images.forEach((b,i)=>{const p=6+16*i;header[p]=sizes[i]===256?0:sizes[i];header[p+1]=header[p];header.writeUInt16LE(1,p+4);header.writeUInt16LE(32,p+6);header.writeUInt32LE(b.length,p+8);header.writeUInt32LE(offset,p+12);offset+=b.length});await mkdir(path.join(root,'assets'),{recursive:true});await writeFile(path.join(root,'assets','volna.png'),images.at(-1));await writeFile(path.join(root,'assets','volna.ico'),Buffer.concat([header,...images]));
console.log('Generated original assets/volna.png and assets/volna.ico');
