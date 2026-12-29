"""Drives a window with posted messages and pictures it without needing it on top."""
import ctypes as C, os, subprocess, sys, time
from ctypes import wintypes as W
import zlib,struct
def png(path,w,h,bgrx):
    rows=bytearray()
    for y in range(h):
        r=bgrx[y*w*4:(y+1)*w*4]; o=bytearray(w*3); o[0::3]=r[2::4]; o[1::3]=r[1::4]; o[2::3]=r[0::4]; rows+=b'\0'+o
    ch=lambda t,d: struct.pack('>I',len(d))+t+d+struct.pack('>I',zlib.crc32(t+d))
    open(path,'wb').write(b'\x89PNG\r\n\x1a\n'+ch(b'IHDR',struct.pack('>IIBBBBB',w,h,8,2,0,0,0))+ch(b'IDAT',zlib.compress(bytes(rows),3))+ch(b'IEND',b''))
u=C.WinDLL('user32',use_last_error=True); g=C.windll.gdi32
u.SetProcessDpiAwarenessContext(C.c_void_p(-4))
u.PostMessageW.argtypes=[W.HWND,W.UINT,C.c_size_t,C.c_ssize_t]
u.SendMessageW.argtypes=[W.HWND,W.UINT,C.c_size_t,C.c_ssize_t]
for f in (u.GetWindowDC,): f.restype=W.HDC; f.argtypes=[W.HWND]
u.PrintWindow.argtypes=[W.HWND,W.HDC,W.UINT]
g.CreateCompatibleDC.restype=W.HDC; g.CreateCompatibleDC.argtypes=[W.HDC]
g.CreateCompatibleBitmap.restype=W.HANDLE; g.CreateCompatibleBitmap.argtypes=[W.HDC,C.c_int,C.c_int]
g.SelectObject.argtypes=[W.HDC,W.HANDLE]; g.DeleteDC.argtypes=[W.HDC]; g.DeleteObject.argtypes=[W.HANDLE]
g.GetDIBits.argtypes=[W.HDC,W.HANDLE,C.c_uint,C.c_uint,C.c_void_p,C.c_void_p,C.c_uint]
def windows(pid):
    out=[]
    @C.WINFUNCTYPE(W.BOOL,W.HWND,W.LPARAM)
    def cb(h,_):
        p=W.DWORD(); u.GetWindowThreadProcessId(h,C.byref(p))
        if p.value==pid and u.IsWindowVisible(h):
            b=C.create_unicode_buffer(200); u.GetWindowTextW(h,b,200); out.append((h,b.value))
        return True
    u.EnumWindows(cb,0); return out
def wait(pid,title,t=8):
    end=time.time()+t
    while time.time()<end:
        for h,n in windows(pid):
            if title in n: return h
        time.sleep(.05)
    raise SystemExit(f'no window {title!r}: {windows(pid)}')
def shot(h,path,crop=True):
    r=W.RECT(); u.GetWindowRect(h,C.byref(r)); w,hh=r.right-r.left,r.bottom-r.top
    dc=u.GetWindowDC(h); m=g.CreateCompatibleDC(dc); b=g.CreateCompatibleBitmap(dc,w,hh); g.SelectObject(m,b)
    u.PrintWindow(h,m,2)
    hdr=(C.c_int32*10)(40,w,-hh,1|32<<16,0,0,0,0,0,0); buf=C.create_string_buffer(w*hh*4)
    g.GetDIBits(m,b,0,hh,buf,hdr,0); g.DeleteDC(m); g.DeleteObject(b)
    png(path,w,hh,buf.raw)
lp=lambda x,y:(y&0xffff)<<16|(x&0xffff)
def move(h,x,y): u.SendMessageW(h,0x200,0,lp(x,y))
def click(h,x,y,msg=0x201):
    move(h,x,y); u.SendMessageW(h,msg,1,lp(x,y)); u.SendMessageW(h,0x202,0,lp(x,y)); time.sleep(.05)
def drag(h,a,b,n=6):
    move(h,*a); u.SendMessageW(h,0x201,1,lp(*a))
    for i in range(1,n+1): u.SendMessageW(h,0x200,1,lp(int(a[0]+(b[0]-a[0])*i/n),int(a[1]+(b[1]-a[1])*i/n)))
    u.SendMessageW(h,0x202,0,lp(*b)); time.sleep(.05)
def key(h,k): u.SendMessageW(h,0x100,k if isinstance(k,int) else ord(k),0); time.sleep(.03)
def text(h,s):
    for c in s: u.SendMessageW(h,0x102,ord(c),0)
def close(h): u.PostMessageW(h,0x10,0,0)
