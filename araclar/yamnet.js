// YAMNet (yamnet.tflite, Apache 2.0) ağırlıklarını src/engine/hear.rs'nin okuduğu sade biçime çevirir.
//   node araclar/yamnet.js yamnet.tflite assets/yamnet.bin [sınıf,sınıf,…]
const fs=require('fs');const b=fs.readFileSync(process.argv[2]);
const u32=p=>b.readUInt32LE(p),i32=p=>b.readInt32LE(p),u16=p=>b.readUInt16LE(p);
const T=p=>({p,f(i){const v=p-i32(p),n=u16(v);const o=4+i*2;return o<n?u16(v+o):0}});
const at=(t,i)=>{const o=t.f(i);return o?t.p+o:0},ind=q=>q+u32(q);
const vec=(t,i)=>{const q=at(t,i);if(!q)return null;const v=ind(q);return{n:u32(v),d:v+4}};
const tabs=(t,i)=>{const v=vec(t,i);return v?Array.from({length:v.n},(_,k)=>T(ind(v.d+k*4))):[]};
const ints=(t,i)=>{const v=vec(t,i);return v?Array.from({length:v.n},(_,k)=>i32(v.d+k*4)):[]};
const str=(t,i)=>{const q=at(t,i);if(!q)return'';const v=ind(q);return b.toString('utf8',v+4,v+4+u32(v))};
const m=T(ind(0));const codes=tabs(m,1).map(c=>{const a=at(c,0)?b.readInt8(at(c,0)):0,d=at(c,3)?i32(at(c,3)):0;return Math.max(a,d)});
const g=tabs(m,2)[0],bufs=tabs(m,4);
const tens=tabs(g,0).map(t=>{const q=at(t,4)?T(ind(at(t,4))):null;const S=q&&vec(q,2),Z=q&&vec(q,3);const bi=at(t,2)?u32(at(t,2)):0;const d=vec(bufs[bi],0);return{shape:ints(t,0),type:at(t,1)?b[at(t,1)]:0,name:str(t,3),scale:S?Array.from({length:S.n},(_,k)=>b.readFloatLE(S.d+k*4)):[],zero:Z?Array.from({length:Z.n},(_,k)=>Number(b.readBigInt64LE(Z.d+k*8))):[],len:d?d.n:0,off:d?d.d:0}});
const ops=tabs(g,3).map(o=>({code:codes[at(o,0)?u32(at(o,0)):0],i:ints(o,1),o:ints(o,2),opt:at(o,4)?T(ind(at(o,4))):null}));
module.exports={b,tens,ops,at,u32,i32,ints,gi:ints(g,1),go:ints(g,2)};
const f32=(t,k)=>b.readFloatLE(t.off+k*4);
const convs=ops.filter(o=>o.code==3||o.code==4),fc=ops.filter(o=>o.code==9).pop();
const total=tens[fc.i[1]].shape[0];
const pick=process.argv[4]?process.argv[4].split(',').map(Number):Array.from({length:total},(_,k)=>k);
const out=[],I=v=>{const x=Buffer.alloc(4);x.writeInt32LE(v);out.push(x)},R=v=>{const x=Buffer.alloc(4);x.writeFloatLE(v);out.push(x)};
I(pick.length);pick.forEach(I);
// Mel süzgeci seyrek: (satır, sütun, değer)
const mel=tens[ops.find(o=>o.code==9).i[1]],nz=[];
for(let r=0;r<64;r++)for(let c=0;c<257;c++){const v=f32(mel,r*257+c);if(v)nz.push([r,c,v])}
I(nz.length);for(const [r,c,v] of nz){I(r*257+c);R(v)}
for(const o of [...convs,fc]){
  const [x,w,s]=o.i.map(k=>tens[k]),y=tens[o.o[0]],rows=o==fc?pick:Array.from({length:s.shape[0]},(_,k)=>k);
  // Son katman gerçek değer verir (ölçek çıkışa bölünmez)
  for(const k of rows)R(x.scale[0]*w.scale[w.scale.length>1?k:0]/(o==fc?1:y.scale[0]));
  for(const k of rows)I(i32(s.off+k*4));
  if(o==fc)for(const k of rows)out.push(b.subarray(w.off+k*1024,w.off+(k+1)*1024));else out.push(b.subarray(w.off,w.off+w.len));
}
const r=Buffer.concat(out);fs.writeFileSync(process.argv[3],r);console.log(pick.length,'sınıf,',convs.length,'katman,',r.length,'bayt');
