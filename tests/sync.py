"""Checks that sound and picture stay together, also after a pause, in MP4 and WebM.
Takes over the mouse for half a minute. Build and run:

    cargo build --features sync-test --target-dir target/sync
    python tests/sync.py target/sync/debug/ScrollSnap.exe
"""
import os,sys,json,struct,glob,shutil,tempfile,tkinter as tk,ctypes as C
from win import *
k=C.windll.kernel32
def now():
    a,b=C.c_int64(),C.c_int64(); k.QueryPerformanceCounter(C.byref(a)); k.QueryPerformanceFrequency(C.byref(b)); return a.value*10_000_000//b.value
run=tempfile.mkdtemp(); shutil.copy(sys.argv[1],run+'/ScrollSnap.exe'); out=run+'/out'; os.makedirs(out)
tone=run+'/tone.txt'; open(tone,'w').write('0')
keys={"shot_key":"Ctrl+Alt+Shift+F9","scroll_key":"Ctrl+Alt+Shift+F10","record_key":"Ctrl+Alt+Shift+F11"}
r=tk.Tk(); r.overrideredirect(1); r.attributes('-topmost',1); r.geometry('640x400+1500+300'); r.configure(bg='black'); r.update()
def pump(s):
    end=time.time()+s
    while time.time()<end: r.update(); time.sleep(.002)
def hot(): 
    for x in (0x11,0x12,0x10,0x7A): u.keybd_event(x,0,0,0)
    for x in (0x7A,0x10,0x12,0x11): u.keybd_event(x,0,2,0)
def flash():
    r.configure(bg='white'); r.update(); open(tone,'w').write(str(now())); pump(.2); r.configure(bg='black'); r.update()
for fmt in ('Mp4','WebM'):
    json.dump(dict(keys,format=fmt,video_folder=out,image_folder=out,system_sound=True),open(run+'/settings.json','w'))
    p=subprocess.Popen([run+'/ScrollSnap.exe'],env=dict(os.environ,SCROLLSNAP_TEST_TONE=tone)); time.sleep(.6)
    hot(); wait(p.pid,'area'); u.SetCursorPos(1500,300); time.sleep(.1); u.mouse_event(2,0,0,0,0); u.SetCursorPos(1800,500); time.sleep(.1); u.SetCursorPos(2140,700); time.sleep(.1); u.mouse_event(4,0,0,0,0)
    h=wait(p.pid,'recording'); pump(1); hot(); pump(1.5); flash(); pump(.8)
    click(h,226,24); pump(1.2); flash(); pump(.3); click(h,226,24); pump(1.5); flash(); pump(.8)   # the middle flash happens while paused
    hot(); end=time.time()+10
    while time.time()<end and any('recording' in n for _,n in windows(p.pid)): pump(.05)
    p.kill()
    f=glob.glob(out+'/Recording*'+fmt.lower())[0]
    v=subprocess.run(['ffmpeg','-v','error','-i',f,'-vf','signalstats,metadata=print:key=lavfi.signalstats.YAVG:file=-','-f','null','-'],capture_output=True,text=True).stdout.split('\n')
    t=0;last=0;on=[]
    for l in v:
        if 'pts_time' in l: t=float(l.split('pts_time:')[1])
        elif 'YAVG' in l:
            y=float(l.split('=')[1]); 
            if y>125 and last<=125: on.append(t)
            last=y
    a=subprocess.run(['ffmpeg','-v','error','-i',f,'-vn','-ac','1','-ar','48000','-f','f32le','-'],capture_output=True).stdout; s=struct.unpack(f'{len(a)//4}f',a)
    son=[];q=0
    for i,x in enumerate(s):
        if abs(x)>.05:
            if i>q+12000 or not son: son.append(i/48000)
            q=i
    print(fmt,'flashes',on,'tones',[round(x,3) for x in son],'sound minus picture ms',[round((b-a)*1000) for a,b in zip(on,son)])
