"""Strict structure check: header, xref, every object, stream lengths, references, trailer."""
import re,sys,zlib
def check(path):
    d=open(path,'rb').read(); bad=[]
    if not d.startswith(b'%PDF-1.'): bad.append('header')
    m=re.search(rb'startxref\n(\d+)\n%%EOF\n?$',d)
    if not m: return ['no startxref']
    at=int(m[1])
    if d[at:at+5]!=b'xref\n': return ['startxref wrong']
    m=re.match(rb'xref\n0 (\d+)\n',d[at:]); n=int(m[1]); p=at+m.end()
    off=[]
    for i in range(n):
        e=d[p:p+20]; p+=20
        if not re.fullmatch(rb'\d{10} \d{5} [nf] \n',e): bad.append(f'xref entry {i} {e}'); break
        off.append(int(e[:10]) if e[17:18]==b'n' else None)
    t=re.match(rb'trailer\n<<(.*?)>>\nstartxref',d[p:],re.S)
    if not t: bad.append('trailer')
    elif int(re.search(rb'/Size (\d+)',t[1])[1])!=n: bad.append('Size')
    refs=set(int(x) for x in re.findall(rb'(\d+) 0 R',t[1])) if t else set()
    order=sorted((o,i) for i,o in enumerate(off) if o is not None); end=None
    streams={}
    for k,(o,i) in enumerate(order):
        stop=order[k+1][0] if k+1<len(order) else at
        b=d[o:stop]; h=b'%d 0 obj\n'%i
        if not b.startswith(h): bad.append(f'obj {i} at {o}'); continue
        if not b.endswith(b'\nendobj\n'): bad.append(f'obj {i} end'); continue
        s=b.find(b'stream\n')
        if s>=0 and b[len(h):len(h)+2]==b'<<':
            head=b[:s]; L=int(re.search(rb'/Length (\d+)',head)[1])
            body=b[s+7:s+7+L]
            if b[s+7+L:]!=b'\nendstream\nendobj\n': bad.append(f'obj {i} length')
            if b'/FlateDecode' in head:
                z=zlib.decompressobj()
                try: body=z.decompress(body)+z.flush(); 
                except Exception as e: bad.append(f'obj {i} {e}')
                if not z.eof or z.unused_data: bad.append(f'obj {i} zlib end')
            streams[i]=(head,body)
        else: head=b
        if head.count(b'<<')!=head.count(b'>>') and b'ID' not in head and b'(' not in head and b'/Title' not in head and s<0: bad.append(f'obj {i} brackets')
        refs|=set(int(x) for x in re.findall(rb'(\d+) 0 R',head))
        # operators
        if s>=0 and (b'/Form' in head or re.search(rb'/Length \d+>> stream\n$',b[:s+7])):
            if b'/FontFile' not in head and body[:4] not in(b'\0\1\0\0',b'\1\0\4\4') and b'begincmap' not in body and body[:1]!=b'{':
                q=len(re.findall(rb'(?:^|\s)q(?=\s)',body)); Q=len(re.findall(rb'(?:^|\s)Q(?=\s|$)',body))
                if q!=Q and b'/Subtype /Image' not in head: bad.append(f'obj {i} q {q} Q {Q}')
                if body.count(b'BT\n')!=body.count(b'ET\n'): bad.append(f'obj {i} BT/ET')
                if re.search(rb'nan|inf|[eE][+-]\d',body) and b'/Subtype /Image' not in head: bad.append(f'obj {i} number')
    for r in refs:
        if r>=n or off[r] is None: bad.append(f'ref {r}')
    unused=[i for i,o in enumerate(off) if o is not None and i not in refs]
    if unused: bad.append(f'unused {unused[:5]}')
    return bad
if __name__=='__main__':
    for p in sys.argv[1:]:
        b=check(p); print(p, 'ok' if not b else b[:8])
