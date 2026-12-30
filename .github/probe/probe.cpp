// Temporary: measures what Windows does with four-finger swipes per registry setting. Removed after use. 
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include <servprov.h>
#include <cstdio>
#include <string>
#include <vector>
#pragma comment(lib,"user32") 
#pragma comment(lib,"gdi32")
#pragma comment(lib,"ole32")
#pragma comment(lib,"advapi32")
struct Params { POINTER_INPUT_TYPE type; ULONG max; POINTER_FEEDBACK_MODE fb; HMONITOR mon; ULONG w, h; int opt; };
typedef HSYNTHETICPOINTERDEVICE (WINAPI *Create2)(const Params*);
static HSYNTHETICPOINTERDEVICE dev;
static const wchar_t* PTP = L"Software\\Microsoft\\Windows\\CurrentVersion\\PrecisionTouchPad";
static const wchar_t* VD = L"Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VirtualDesktops";
static int W, H, shot;
static void pump(DWORD ms){ DWORD e=GetTickCount()+ms; MSG m; do { while(PeekMessageW(&m,0,0,0,PM_REMOVE)) DispatchMessageW(&m); Sleep(2);} while((int)(e-GetTickCount())>0); }
static void put(const wchar_t* n, DWORD v){ RegSetKeyValueW(HKEY_CURRENT_USER,PTP,n,REG_DWORD,&v,4); }
static void broadcast(){ DWORD_PTR r; SendMessageTimeoutW(HWND_BROADCAST,WM_SETTINGCHANGE,0,(LPARAM)PTP,SMTO_ABORTIFHUNG,2000,&r); SendMessageTimeoutW(HWND_BROADCAST,WM_SETTINGCHANGE,0,(LPARAM)L"PrecisionTouchPad",SMTO_ABORTIFHUNG,2000,&r); pump(700); }
struct Cache : IUnknown { virtual HRESULT __stdcall OnSettingChanged(int)=0; virtual HRESULT __stdcall GetBOOL(int,BOOL*)=0; virtual HRESULT __stdcall GetDWORD(int,DWORD*)=0; };
static Cache* cache(){ GUID c={0xc2f03a33,0x21f5,0x47fa,{0xb4,0xbb,0x15,0x63,0x62,0xa2,0xf2,0x39}},s={0x53660488,0x8855,0x460b,{0xa9,0xab,0x5c,0xfc,0x6b,0x50,0x12,0xca}},i={0x4214f6fa,0xeb36,0x4e2f,{0x9c,0xa2,0x23,0xfd,0xc1,0x83,0x2d,0xf7}};
  IServiceProvider*p=0; HRESULT h=CoCreateInstance(c,0,CLSCTX_LOCAL_SERVER,__uuidof(IServiceProvider),(void**)&p); if(FAILED(h)){printf("shell %08lx\n",h);return 0;} Cache*r=0; h=p->QueryService(s,i,(void**)&r); p->Release(); if(FAILED(h)) printf("cache %08lx\n",h); return r; }
static void values(const char* w){ printf("  cache %s:",w); if(auto c=cache()){ for(int id:{0x11,0x12,0x1C,0x20,0x1E,0x22,0x0F,0x10}){ DWORD v=0xdead; HRESULT h=c->GetDWORD(id,&v); if(h) printf(" %02x=(%08lx)",id,h); else printf(" %02x=%lx",id,v);} c->Release(); } printf("\n"); }
static void notify(){ if(auto c=cache()){ for(int id:{0x1C,0x1E,0x20,0x22,0x12}){ HRESULT h=c->OnSettingChanged(id); if(h) printf("  notify %02x %08lx\n",id,h);} c->Release(); } pump(500); }
static int desktop(){ BYTE ids[1600],cur[16]; DWORD n=sizeof ids,c=16; if(RegGetValueW(HKEY_CURRENT_USER,VD,L"VirtualDesktopIDs",RRF_RT_REG_BINARY,0,ids,&n)) return -1; if(RegGetValueW(HKEY_CURRENT_USER,VD,L"CurrentVirtualDesktop",RRF_RT_REG_BINARY,0,cur,&c)) return -2; for(DWORD i=0;i<n/16;i++) if(!memcmp(ids+i*16,cur,16)) return i+1; return -3; }
static void key(WORD k,bool up){ INPUT i{}; i.type=INPUT_KEYBOARD; i.ki.wVk=k; i.ki.dwFlags=(up?KEYEVENTF_KEYUP:0)|((k==VK_LEFT||k==VK_RIGHT||k==VK_LWIN)?KEYEVENTF_EXTENDEDKEY:0); SendInput(1,&i,sizeof i); }
static void chord(WORD k){ key(VK_LWIN,0); key(VK_CONTROL,0); key(k,0); key(k,1); key(VK_CONTROL,1); key(VK_LWIN,1); pump(1500); }
static std::string front(){ char c[128]=""; GetClassNameA(GetForegroundWindow(),c,128); return c; }
// Share of red and blue on the middle row, and a small picture.
static void look(const char* tag, bool save){
  HDC s=GetDC(0),m=CreateCompatibleDC(s); HBITMAP b=CreateCompatibleBitmap(s,W,H); SelectObject(m,b); BitBlt(m,0,0,W,H,s,0,0,SRCCOPY|CAPTUREBLT);
  BITMAPINFO bi{}; bi.bmiHeader={sizeof(BITMAPINFOHEADER),W,-H,1,32,BI_RGB}; std::vector<DWORD> p(W*H); GetDIBits(m,b,0,H,p.data(),&bi,DIB_RGB_COLORS);
  int red=0,blue=0,all=0,other=0; for(int y=0;y<H;y+=8)for(int x=0;x<W;x+=4){ DWORD c=p[y*W+x]; int r=(c>>16)&255,g=(c>>8)&255,bl=c&255; all++; if(r>150&&g<90&&bl<90)red++; else if(bl>150&&r<90&&g<90)blue++; else other++; }
  int xr=-1; for(int x=0;x<W;x++){ DWORD c=p[(H/2)*W+x]; if((c&255)>150&&((c>>16)&255)<90&&((c>>8)&255)<90){xr=x;break;} }
  printf(" [%s r%d b%d x%d D%d %s]",tag+(tag[0]==' '?2:0),red*100/all,blue*100/all,xr,desktop(),front().substr(0,9).c_str());
  if(save){ char f[200]; sprintf_s(f,"pics/%02d-%s.bmp",shot++,tag); for(char*q=f+5;*q;q++) if(*q==' '||*q=='/')*q='_'; bi.bmiHeader.biHeight=-H; FILE*o; if(!fopen_s(&o,f,"wb")){ BITMAPFILEHEADER h{0x4D42,(DWORD)(54+p.size()*4),0,0,54}; fwrite(&h,14,1,o); fwrite(&bi.bmiHeader,40,1,o); fwrite(p.data(),4,p.size(),o); fclose(o);} }
  DeleteObject(b); DeleteDC(m); ReleaseDC(0,s); }
static DWORD tm_;
static bool frame(double dx,double dy,int state){ // state 0 down/move, 1 up; mm
  POINTER_TYPE_INFO t[4]{}; tm_+=10; for(int i=0;i<4;i++){ t[i].type=(POINTER_INPUT_TYPE)5; auto&q=t[i].touchInfo.pointerInfo; q.pointerType=(POINTER_INPUT_TYPE)5; q.pointerId=i; q.pointerFlags=state?POINTER_FLAG_CONFIDENCE:(POINTER_FLAG_INRANGE|POINTER_FLAG_INCONTACT|POINTER_FLAG_CONFIDENCE); q.ptHimetricLocation={(LONG)(3200+i*1200+dx*100),(LONG)(3000+(i==0||i==3?300:0)+dy*100)}; q.dwTime=tm_; }
  BOOL ok=InjectSyntheticPointerInput(dev,t,4); if(!ok) printf("  inject failed %lu\n",GetLastError()); pump(8); return ok; }
// Slowly to `mm` in direction (ux,uy) with three stops; then back if `back`; then lift.
static void swipe(const char* name,double ux,double uy,double mm,bool back){
  printf("\n %s%s:",name,back?" and back":""); frame(0,0,0); for(int i=0;i<5;i++)frame(0,0,0);
  int n=60; char tag[80]; for(int i=1;i<=n;i++){ double d=mm*i/n; frame(ux*d,uy*d,0); if(i%15==0){ for(int k=0;k<25;k++)frame(ux*d,uy*d,0); sprintf_s(tag,"%d",(int)d); look(tag,true);} }
  if(back) { for(int i=n;i>=0;i--)frame(ux*mm*i/n,uy*mm*i/n,0); for(int k=0;k<25;k++)frame(0,0,0); look("  back at start",true); frame(0,0,1);} else frame(ux*mm,uy*mm,1);
  pump(1500); look("  after lifting",true); }
static void home(){ for(int i=0;i<3&&front().find("Probe")==std::string::npos;i++){ key(VK_ESCAPE,0);key(VK_ESCAPE,1);pump(900);} while(desktop()==2) chord(VK_LEFT); }
static void all(const char* cfg){ printf("== %s\n",cfg); fflush(stdout); home();
  swipe("left",-1,0,32,true); home(); swipe("left",-1,0,32,false); swipe("right",1,0,32,false); home(); swipe("up",0,-1,24,true); home(); swipe("up",0,-1,24,false); swipe("down",0,1,24,false); home(); swipe("down",0,1,24,false); home(); printf("\n"); fflush(stdout); }
static HWND window(COLORREF c,const wchar_t* t){ HWND h=CreateWindowW(L"Probe",t,WS_OVERLAPPEDWINDOW,0,0,W,H,0,0,0,0); SetClassLongPtrW(h,GCLP_HBRBACKGROUND,0); SetWindowLongPtrW(h,GWLP_USERDATA,c); ShowWindow(h,SW_MAXIMIZE); SetForegroundWindow(h); pump(700); return h; }
static LRESULT CALLBACK wp(HWND h,UINT m,WPARAM w,LPARAM l){ if(m==WM_PAINT){ PAINTSTRUCT p; HDC d=BeginPaint(h,&p); HBRUSH b=CreateSolidBrush((COLORREF)GetWindowLongPtrW(h,GWLP_USERDATA)); RECT r; GetClientRect(h,&r); FillRect(d,&r,b); DeleteObject(b); EndPaint(h,&p); return 0;} return DefWindowProcW(h,m,w,l); }
int main(){ CoInitializeEx(0,COINIT_APARTMENTTHREADED); SetProcessDPIAware(); W=GetSystemMetrics(0);H=GetSystemMetrics(1); CreateDirectoryA("pics",0);
  auto c2=(Create2)GetProcAddress(GetModuleHandleW(L"user32"),"CreateSyntheticPointerDevice2"); printf("screen %dx%d, CreateSyntheticPointerDevice2 %s\n",W,H,c2?"present":"MISSING"); if(!c2) return 0;
  Params p{(POINTER_INPUT_TYPE)5,5,POINTER_FEEDBACK_NONE,0,10000,6000,1}; dev=c2(&p); printf("device %p error %lu\n",(void*)dev,dev?0:GetLastError()); if(!dev){ p.opt=3; dev=c2(&p); printf("gesture only %p error %lu\n",(void*)dev,dev?0:GetLastError()); } if(!dev) return 0;
  WNDCLASSW wc{}; wc.lpfnWndProc=wp; wc.lpszClassName=L"Probe"; wc.hCursor=LoadCursor(0,IDC_ARROW); RegisterClassW(&wc);
  window(RGB(220,20,20),L"Red"); look("start",true); chord('D'); window(RGB(20,20,220),L"Blue"); look("second desktop",true); chord(VK_LEFT); look("first again",true);
  values("at start"); all("untouched");
  put(L"FourFingerSlideEnabled",0); broadcast(); values("0, broadcast only"); all("0, broadcast only");
  notify(); values("0, notified"); all("0, notified");
  put(L"FourFingerUp",2);put(L"FourFingerLeft",4);put(L"FourFingerRight",4);put(L"FourFingerDown",0); put(L"FourFingerSlideEnabled",0xFFFF); notify(); values("custom"); all("custom: up 2, left/right 4, down 0");
  put(L"FourFingerLeft",0); put(L"FourFingerUp",0); notify(); values("only right"); all("custom: only right");
  put(L"FourFingerSlideEnabled",2); notify(); values("2"); all("preset 2");
  return 0; }
