import io, ast, hashlib, json, os, resource, signal, statistics, subprocess, sys, tarfile, time
from pathlib import Path

home = Path.home()
live = Path('/home/natepiano/rust/cargo-liner')
script = Path(__file__).resolve()
clock = time.time_ns

def pack():
    git = live / '.git'
    journal = git / 'cargo-berth/journal.ndjson'
    before = journal.stat()
    def refs():
        return subprocess.check_output(['git','-C',live,'for-each-ref','--format=%(refname) %(objectname)'])
    initial = refs()
    frozen = {}
    for name in ['worktrees','refs','info','cargo-berth','config','config.worktree','HEAD','index','packed-refs','cargo-berth-worktree-id']:
        source = git/name
        for path in [source,*source.rglob('*')]:
            if path.name.endswith('.lock'):
                continue
            assert not path.is_symlink()
            frozen[path] = path.read_bytes() if path.is_file() else None
    assert initial==refs()
    assert before.st_ino==journal.stat().st_ino and before.st_mtime_ns==journal.stat().st_mtime_ns
    assert before.st_size==len(frozen[journal])
    with tarfile.open(fileobj=sys.stdout.buffer, mode='w|gz', compresslevel=1, format=tarfile.GNU_FORMAT) as out:
        def blob(dest, data):
            info = tarfile.TarInfo(dest)
            info.size = len(data)
            out.addfile(info,io.BytesIO(data))
        blob('refs.snapshot',initial)
        for path, data in frozen.items():
            dest = 'repo/.git/'+str(path.relative_to(git))
            if data is None:
                out.add(path,dest,recursive=False)
            else:
                blob(dest,data)
        def add(path, dest):
            assert path.lstat().st_size < 2**30, path
            out.add(path, dest, recursive=False)
        add(script,'board.py')
        add(home/'.claude/scripts/lib/berth_board.py','berth_board.py')
        add(home/'.claude/scripts/style/style_next_adapter.py','adapter.py')
        for name in ['objects']:
            source = git/name
            add(source,'repo/.git/'+name)
            for path in source.rglob('*'):
                if not path.name.endswith('.lock'):
                    add(path,'repo/.git/'+str(path.relative_to(git)))
        roots = [(live,'repo')]
        for item in [path.parent for path in frozen if path.name=='gitdir']:
            dot = Path(frozen[item/'gitdir'].decode().strip())
            if dot.is_file():
                assert Path(dot.read_text().strip().removeprefix('gitdir: ')).resolve()==item
                roots.append((dot.parent,'trees/'+item.name))
        for root, dest in roots:
            add(root,dest)
            names = subprocess.check_output(['git','-C',root,'ls-files','-z','--cached','--others','--exclude-standard'])
            for name in set(names.decode().split(chr(0)))-{''}:
                path = root/name
                if path.is_file() or path.is_symlink():
                    add(path,dest+'/'+name)
        print('source',before.st_dev,before.st_ino,before.st_size,len(roots),len(initial.splitlines()),hashlib.sha256(initial).hexdigest(),file=sys.stderr)

def prepare(root):
    repo = root/'repo'
    git = repo/'.git'
    ledger = git/'cargo-berth'
    journal = ledger/'journal.ndjson'
    cp = ledger/'replay-checkpoint.json'
    header, data = cp.read_bytes().split(b'\n',1)
    header = json.loads(header)
    st = journal.stat()
    print('checkpoint',header['journal'], header['end_offset'],st.st_size)
    header['journal'] = dict(device=st.st_dev,inode=st.st_ino)
    cp.write_bytes(json.dumps(header,separators=(',',':')).encode()+b'\n'+data)
    for item in (git/'worktrees').iterdir():
        dot = root/'trees'/item.name/'.git'
        assert (item/'commondir').read_text().strip()=='../..'
        (item/'gitdir').write_text(str(dot)+'\n')
        if dot.parent.exists():
            dot.write_text('gitdir: '+str(item)+'\n')
    assert not (git/'objects/info/alternates').exists()
    refs = subprocess.check_output(['git','-C',repo,'for-each-ref','--format=%(refname) %(objectname)'])
    assert refs==(root/'refs.snapshot').read_bytes()
    print('copy',len(refs.splitlines()),hashlib.sha256(refs).hexdigest())
    print(subprocess.check_output(['git','-C',repo,'worktree','list'],text=True))
    return repo,journal

def guard(signum, frame):
    # Enforce the RSS budget for the private process group on Darwin.
    signal.setitimer(signal.ITIMER_REAL,0)
    rows = subprocess.check_output(['/bin/ps','-axo','pgid=,rss='],text=True)
    used = sum(int(rss) for group,rss in map(str.split,rows.splitlines()) if int(group)==os.getpgrp())
    if used >= 2**21:
        os.killpg(os.getpgrp(),signal.SIGKILL)
    signal.setitimer(signal.ITIMER_REAL,0.1)

def run():
    if sys.platform=='darwin':
        os.setpgrp()
        signal.signal(signal.SIGALRM,guard)
        guard(None,None)
    root = script.parent
    sys.path.insert(0,str(root))
    import berth_board
    code = ast.parse((root/'adapter.py').read_text())
    node = next(n for n in code.body if getattr(n,'name','')=='_board_value')
    scope = dict(berth_board=berth_board, BoardNotRead=type('BoardNotRead',(),{}),SelectionBoard=object)
    exec(compile(ast.Module([node],[]),'adapter.py','exec'),scope)
    reduce = scope['_board_value']
    repo,journal = prepare(root)
    results = []
    for i in range(21):
        start = clock()
        r = subprocess.run([root/'cargo-berth','board','--json'],cwd=repo,capture_output=True,text=True)
        end = clock()
        if not r.stdout.strip():
            raise ValueError(r.stderr[:2000])
        try:
            board = reduce(berth_board._parse_board(json.loads(r.stdout)))
        except Exception:
            print(r.stderr[:1500],r.stdout[:500])
            raise
        finish = clock()
        trace = [s.split() for s in r.stderr.splitlines() if s.startswith('D ')]
        offsets = [s for s in r.stderr.splitlines() if s.startswith('offset ')]
        assert offsets and all(int(s.split()[1])>0 for s in offsets),r.stderr[:1200]
        assert not r.returncode and len(board['reservations'])>0 and trace[-1][1]=='6',r.stderr[:1500]
        times = [0]*8
        prev,stage = start,1
        for _,part,name,stamp in trace:
            assert prev<=int(stamp)<=end
            times[stage]+=int(stamp)-prev
            prev,stage=int(stamp),int(part)
        times[6]+=end-prev
        times[7]=finish-end
        row=[x/1e6 for x in times[1:]+[sum(times[1:6]),finish-start]]
        print(i, row,'passes',sum(t[2]=='pass' for t in trace),'attempts',sum(t[2]=='attempt' for t in trace),offsets,'bytes',len(r.stdout.encode()),'rows',len(board['reservations']), 'journal',journal.stat().st_size)
        if i:
            results.append(row)
    for name,series in zip('start replay changes git finish render python reconcile total'.split(),zip(*results)):
        print(name, *[round(v,3) for v in (statistics.median(series),sorted(series)[18],max(series))])
    print('rss self child',*[resource.getrusage(who).ru_maxrss for who in (0,-1)])

if __name__=='__main__':
    if sys.argv[1:] == ['pack']:
        pack()
    else:
        run()
