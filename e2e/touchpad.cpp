// Runs the real macpadify.exe on Windows 11 with a simulated precision touchpad, and checks what
// Windows does. CI runs it (`.github/workflows/ci.yml`, "Gestures on Windows 11").
//
// Usage: touchpad.exe <macpadify.exe> [minutes]. With minutes, it does random gestures for that long instead
// (`.github/workflows/soak.yml`): no button or key may stay down, and memory must stay flat. The folder of
// the exe needs `MacPadifyData\settings.toml`. This changes the
// desktops and the touchpad settings of the account it runs in. It needs a real display: Windows Server
// has no simulated touchpads.
//
// It shows what the program and Windows make of clean contacts. It does not show how a hand feels.
#define NOMINMAX
#define _WIN32_WINNT 0x0A00
#include <windows.h>
#include <psapi.h>
#include <servprov.h>

#include <algorithm>
#include <atomic>
#include <cmath>
#include <cstdio>
#include <functional>
#include <random>
#include <string>
#include <thread>
#include <vector>
#pragma comment(lib, "user32")
#pragma comment(lib, "gdi32")
#pragma comment(lib, "ole32")
#pragma comment(lib, "advapi32")

static const POINTER_INPUT_TYPE TOUCHPAD = (POINTER_INPUT_TYPE)5;
static int W, H, failures, pictures;

static void wait(DWORD ms) {
  DWORD start = GetTickCount();
  MSG m;
  do {
    while (PeekMessageW(&m, 0, 0, 0, PM_REMOVE)) DispatchMessageW(&m);
    Sleep(2);
  } while (GetTickCount() - start < ms);
}
static bool until(DWORD ms, const std::function<bool()>& f) {
  for (DWORD start = GetTickCount(); GetTickCount() - start < ms; wait(20))
    if (f()) return true;
  return f();
}
static void check(bool ok, const std::string& what) {
  printf("%s %s\n", ok ? "ok    " : "FAILED", what.c_str());
  fflush(stdout);
  failures += !ok;
}

// ---- what Windows says ----

// The desktop in front, from 1. 0: there has only ever been one.
static int desktop(int* count = 0) {
  const wchar_t* key = L"Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VirtualDesktops";
  BYTE all[1600], one[16];
  DWORD n = sizeof all, size = sizeof one;
  if (RegGetValueW(HKEY_CURRENT_USER, key, L"VirtualDesktopIDs", RRF_RT_REG_BINARY, 0, all, &n) ||
      RegGetValueW(HKEY_CURRENT_USER, key, L"CurrentVirtualDesktop", RRF_RT_REG_BINARY, 0, one, &size))
    return 0;
  if (count) *count = n / 16;
  for (DWORD i = 0; i < n / 16; i++)
    if (!memcmp(all + i * 16, one, 16)) return i + 1;
  return 0;
}
static std::string front() {
  char name[128] = "";
  GetClassNameA(GetForegroundWindow(), name, 128);
  return name;
}
static bool taskView() { return front() == "XamlExplorerHostIslandWindow"; }

struct Cache : IUnknown {
  virtual HRESULT __stdcall OnSettingChanged(int) = 0;
  virtual HRESULT __stdcall GetBOOL(int, BOOL*) = 0;
  virtual HRESULT __stdcall GetDWORD(int, DWORD*) = 0;
};
// The touchpad setting the shell goes by. 0x11, 0x12: three- and four-finger swipes.
static int shellSetting(int id) {
  GUID shell = {0xc2f03a33, 0x21f5, 0x47fa, {0xb4, 0xbb, 0x15, 0x63, 0x62, 0xa2, 0xf2, 0x39}};
  GUID service = {0x53660488, 0x8855, 0x460b, {0xa9, 0xab, 0x5c, 0xfc, 0x6b, 0x50, 0x12, 0xca}};
  GUID iid = {0x4214f6fa, 0xeb36, 0x4e2f, {0x9c, 0xa2, 0x23, 0xfd, 0xc1, 0x83, 0x2d, 0xf7}};
  IServiceProvider* p = 0;
  Cache* cache = 0;
  DWORD value = 0;
  if (FAILED(CoCreateInstance(shell, 0, CLSCTX_LOCAL_SERVER, __uuidof(IServiceProvider), (void**)&p))) return -1;
  HRESULT h = p->QueryService(service, iid, (void**)&cache);
  p->Release();
  if (FAILED(h)) return -1;
  h = cache->GetDWORD(id, &value);
  cache->Release();
  return FAILED(h) ? -1 : (int)value;
}

// Takes a picture. Returns where the blue desktop begins in it, in hundredths of the width; 100: not there.
static int blueFrom(const char* name) {
  HDC screen = GetDC(0), dc = CreateCompatibleDC(screen);
  HBITMAP bitmap = CreateCompatibleBitmap(screen, W, H);
  HGDIOBJ old = SelectObject(dc, bitmap);
  BitBlt(dc, 0, 0, W, H, screen, 0, 0, SRCCOPY | CAPTUREBLT);
  SelectObject(dc, old);
  BITMAPINFO info{};
  info.bmiHeader = {sizeof(BITMAPINFOHEADER), W, -H, 1, 32, BI_RGB};
  std::vector<DWORD> pixels(W * H);
  GetDIBits(dc, bitmap, 0, H, pixels.data(), &info, DIB_RGB_COLORS);
  DeleteObject(bitmap);
  DeleteDC(dc);
  ReleaseDC(0, screen);
  char path[200];
  sprintf_s(path, "pictures/%02d-%s.bmp", ++pictures, name);
  FILE* f;
  if (!fopen_s(&f, path, "wb")) {
    BITMAPFILEHEADER head{0x4D42, (DWORD)(54 + pixels.size() * 4), 0, 0, 54};
    fwrite(&head, 14, 1, f);
    fwrite(&info.bmiHeader, 40, 1, f);
    fwrite(pixels.data(), 4, pixels.size(), f);
    fclose(f);
  }
  for (int x = 0; x < W; x++) {
    DWORD c = pixels[H / 2 * W + x];
    if ((c & 255) > 150 && (c >> 16 & 255) < 90 && (c >> 8 & 255) < 90) return x * 100 / W;
  }
  return 100;
}

// ---- keys and windows ----

static void keys(std::vector<WORD> chord) {
  std::vector<INPUT> in;
  auto add = [&](WORD k, DWORD flags) {
    INPUT i{};
    i.type = INPUT_KEYBOARD;
    i.ki.wVk = k;
    i.ki.dwFlags = flags | (k == VK_LEFT || k == VK_RIGHT || k == VK_LWIN ? KEYEVENTF_EXTENDEDKEY : 0);
    in.push_back(i);
  };
  for (WORD k : chord) add(k, 0);
  for (size_t i = chord.size(); i--;) add(chord[i], KEYEVENTF_KEYUP);
  SendInput((UINT)in.size(), in.data(), sizeof(INPUT));
  wait(1200);
}
static LRESULT CALLBACK paint(HWND h, UINT m, WPARAM w, LPARAM l) {
  if (m != WM_PAINT) return DefWindowProcW(h, m, w, l);
  PAINTSTRUCT p;
  HBRUSH brush = CreateSolidBrush((COLORREF)GetWindowLongPtrW(h, GWLP_USERDATA));
  FillRect(BeginPaint(h, &p), &p.rcPaint, brush);
  DeleteObject(brush);
  EndPaint(h, &p);
  return 0;
}
static HWND window(COLORREF color, const wchar_t* title) {
  HWND h = CreateWindowW(L"E2E", title, WS_OVERLAPPEDWINDOW, 0, 0, W, H, 0, 0, 0, 0);
  SetWindowLongPtrW(h, GWLP_USERDATA, color);
  ShowWindow(h, SW_MAXIMIZE);
  SetForegroundWindow(h);
  wait(700);
  return h;
}
static HWND red;
// The consoles of the runner come and go, and take the front.
static BOOL CALLBACK hideConsole(HWND h, LPARAM) {
  char name[64] = "";
  GetClassNameA(h, name, 64);
  bool console = !strcmp(name, "ConsoleWindowClass") || !strcmp(name, "CASCADIA_HOSTING_WINDOW_CLASS");
  if (console && IsWindowVisible(h)) ShowWindowAsync(h, SW_HIDE);
  return TRUE;
}
// Back to the red window on the first desktop.
static void home() {
  EnumWindows(hideConsole, 0);
  wait(200);
  for (int i = 0; i < 3 && front() != "E2E"; i++) {
    keys({VK_ESCAPE});
    if (desktop() == 1) SetForegroundWindow(red);
    wait(300);
  }
  for (int i = 0; i < 4 && desktop() > 1; i++) keys({VK_LWIN, VK_CONTROL, VK_LEFT});
  if (desktop() != 1 || front() != "E2E") printf("  not at home: desktop %d, %s\n", desktop(), front().c_str());
}
// Red on the first of three desktops, blue on the second.
static bool desktops() {
  int count = 0;
  for (int i = 0; i < 6 && count < 3; i++) {
    int before = count;
    keys({VK_LWIN, VK_CONTROL, 'D'});
    until(4000, [&] { return desktop(&count) && count > before; });
  }
  auto go = [&](int to) {
    for (int i = 0; i < 6 && desktop() != to; i++) keys({VK_LWIN, VK_CONTROL, WORD(desktop() > to ? VK_LEFT : VK_RIGHT)});
    wait(500);
    return desktop() == to;
  };
  EnumWindows(hideConsole, 0);
  if (count != 3 || !go(1)) return false;
  red = window(RGB(220, 20, 20), L"Red");
  if (!go(2)) return false;
  window(RGB(20, 20, 220), L"Blue");
  bool blue = blueFrom("blue") < 5;
  return go(1) && blue && blueFrom("red") == 100;
}

// ---- fingers ----

struct Params {
  POINTER_INPUT_TYPE type;
  ULONG count;
  POINTER_FEEDBACK_MODE mode;
  HMONITOR monitor;
  ULONG width, height;
  int options;
};
struct P {
  double x, y;
};
static const double PI = 3.14159265358979;
static HSYNTHETICPOINTERDEVICE pad;
static DWORD now;
static std::vector<P> down;  // mm; the touchpad is 100 x 60

static void report(bool lifting = false, size_t from = 0) {
  POINTER_TYPE_INFO t[5]{};
  now += 8;
  for (size_t i = 0; i < down.size(); i++) {
    t[i].type = TOUCHPAD;
    POINTER_INFO& p = t[i].touchInfo.pointerInfo;
    p.pointerType = TOUCHPAD;
    p.pointerId = (UINT)i;
    p.pointerFlags = POINTER_FLAG_CONFIDENCE;
    if (!lifting || i < from) p.pointerFlags |= POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT;
    p.ptHimetricLocation = {(LONG)(down[i].x * 100), (LONG)(down[i].y * 100)};
    p.dwTime = now;
  }
  if (!InjectSyntheticPointerInput(pad, t, (UINT)down.size())) check(false, "the touchpad reports");
  wait(8);
}
static void rest(int ms) {
  for (int i = 0; i < ms / 8; i++) report();
}
static void land(std::vector<P> more) {
  down.insert(down.end(), more.begin(), more.end());
  rest(60);
}
static void each(std::vector<P> by, int ms) {
  auto start = down;
  int n = std::max(1, ms / 8);
  for (int k = 1; k <= n; k++) {
    for (size_t i = 0; i < down.size(); i++)
      down[i] = {start[i].x + by[i].x * k / n, start[i].y + by[i].y * k / n};
    report();
  }
}
static void move(double x, double y, int ms) { each(std::vector<P>(down.size(), P{x, y}), ms); }
static void lift() {
  report(true);
  down.clear();
}
// `blueFrom` while the fingers rest: a touchpad that says nothing has none on it.
static int blueNow(const char* name) {
  int x = 0;
  std::atomic<bool> done{false};
  std::thread look([&] {
    x = blueFrom(name);
    done = true;
  });
  while (!done) report();
  look.join();
  return x;
}
static void hand(int n) {
  std::vector<P> at{{32, 32}, {44, 30}, {56, 30}, {68, 33}};
  land({at.begin(), at.begin() + n});
}

static void desktopIs(int want, const char* what) {
  until(1000, [&] { return desktop() == want; });
  wait(700);  // a second change would come now
  char text[200];
  sprintf_s(text, "%s: desktop %d, want %d", what, desktop(), want);
  check(desktop() == want, text);
}

static void gestures() {
  hand(4);
  move(-10, 0, 250);
  rest(120);
  int close = blueNow("left-10mm");
  move(-12, 0, 300);
  rest(120);
  int further = blueNow("left-22mm");
  bool still = desktop() == 1;
  char text[200];
  sprintf_s(text, "the next desktop comes in with the fingers: from %d%%, then %d%% of the width", close, further);
  check(still && close < 100 && further < close - 10, text);
  lift();
  desktopIs(2, "four fingers left");
  hand(4);
  move(20, 0, 300);
  lift();
  desktopIs(1, "four fingers right");

  hand(4);
  move(-25, 0, 300);
  move(22, 0, 400);
  rest(100);
  lift();
  desktopIs(1, "left and back again");
  // Lifted on the way back, from ever farther out.
  for (int far_ : {14, 20, 26, 32, 32}) {
    hand(4);
    move(-far_, 0, 300);
    rest(60);
    move(7, 0, 48);
    lift();
    sprintf_s(text, "%d mm left, then flung back", far_);
    desktopIs(1, text);
    home();
  }
  // Broken off in full flight.
  for (int k = 0; k < 4; k++) {
    hand(4);
    move(-28, 0, 350);
    land({{80, 36}});
    rest(300);
    lift();
    desktopIs(1, "a fifth finger in the middle of a swipe");
    home();
  }
  hand(4);
  move(-7, 0, 300);
  rest(100);
  lift();
  desktopIs(1, "a little to the left, slowly");

  hand(4);
  move(-9, 0, 48);
  lift();
  desktopIs(2, "a short flick left");
  home();
  for (int i = 0; i < 2; i++) {
    hand(4);
    move(-16, 0, 80);
    lift();
    wait(120);
  }
  desktopIs(3, "two flicks in a row");
  home();
  hand(4);
  move(20, 0, 200);
  lift();
  desktopIs(1, "right on the first desktop");

  hand(4);
  move(0, -18, 250);
  check(until(1500, taskView), "four fingers up open Task View");
  rest(400);
  move(0, 14, 250);
  check(until(1500, [] { return !taskView(); }), "and going back down closes it");
  lift();
  wait(900);
  check(!taskView(), "and it stays closed");
  home();

  hand(4);
  move(0, -18, 250);
  lift();
  wait(1200);
  check(taskView(), "Task View stays open after four fingers up");
  blueFrom("task-view");
  hand(4);
  move(-20, 0, 250);
  lift();
  desktopIs(2, "four fingers left in Task View");
  home();

  hand(4);
  move(0, 18, 250);
  lift();
  wait(900);
  blueFrom("app-windows");
  check(front() == "MacPadify.AppWindows", "four fingers down show the windows of this app: " + front());
  home();

  // A thumb that joins a three-finger drag: Windows' own swipe would take these for four fingers.
  for (int after : {0, 24, 100, 300}) {
    SetCursorPos(W / 2, H / 2);
    std::vector<P> three{{32, 26}, {44, 24}, {56, 26}};
    if (after == 0) {
      three.push_back({40, 54});
      land(three);
    } else {
      down = three;
      rest(after);
      land({{40, 54}});
    }
    each({{20, 0}, {20, 0}, {20, 0}, {0, 0}}, 300);
    bool drags = GetAsyncKeyState(VK_LBUTTON) < 0;
    lift();
    wait(1200);
    sprintf_s(text, "three-finger drag with a thumb after %d ms: %s, desktop %d, %s", after,
              drags ? "drags" : "does not drag", desktop(), front().c_str());
    check(drags && desktop() == 1 && !taskView() && GetAsyncKeyState(VK_LBUTTON) >= 0, text);
    home();
  }

  // Closing and opening the hand is one thing, and none of the swipes.
  for (int way : {-1, 1}) {
    double size = way < 0 ? 1 : 0.4;
    std::vector<P> at{{34, 16}, {46, 12}, {58, 16}, {44, 48}}, by;
    for (P& p : at) {
      by.push_back({(p.x - 46) * 0.6 * way, (p.y - 26) * 0.6 * way});
      p = {46 + (p.x - 46) * size, 26 + (p.y - 26) * size};
    }
    land(at);
    each(by, 300);
    lift();
    wait(1200);
    std::string seen = front();
    sprintf_s(text, "the hand %s: %s, desktop %d", way < 0 ? "closes" : "opens", seen.c_str(), desktop());
    check(desktop() == 1 && !taskView() && seen != "E2E", text);
    if (way > 0) keys({VK_LWIN, 'D'});
    home();
  }
}

// ---- the long run ----

static bool plugIn() {
  typedef HSYNTHETICPOINTERDEVICE(WINAPI * Create)(const Params*);
  auto create = (Create)GetProcAddress(GetModuleHandleW(L"user32"), "CreateSyntheticPointerDevice2");
  Params params{TOUCHPAD, 5, POINTER_FEEDBACK_NONE, 0, 10000, 6000, 1};
  pad = create ? create(&params) : 0;
  return pad != 0;
}
// The buttons and modifier keys that are down.
static std::string held() {
  const std::pair<int, const char*> all[] = {
      {VK_LBUTTON, "left "}, {VK_RBUTTON, "right "}, {VK_MBUTTON, "middle "}, {VK_XBUTTON1, "x1 "}, {VK_XBUTTON2, "x2 "},
      {VK_SHIFT, "Shift "}, {VK_CONTROL, "Ctrl "}, {VK_MENU, "Alt "}, {VK_LWIN, "Win "}, {VK_RWIN, "RWin "}};
  std::string s;
  for (auto& k : all)
    if (GetAsyncKeyState(k.first) < 0) s += k.second;
  return s;
}
struct Use {
  double mb;
  DWORD handles, gdi, user;
};
static Use use(HANDLE app) {
  PROCESS_MEMORY_COUNTERS_EX m{sizeof m};
  Use u{};
  K32GetProcessMemoryInfo(app, (PROCESS_MEMORY_COUNTERS*)&m, sizeof m);
  GetProcessHandleCount(app, &u.handles);
  u.mb = m.PrivateUsage / 1048576.0;
  u.gdi = GetGuiResources(app, GR_GDIOBJECTS);
  u.user = GetGuiResources(app, GR_USEROBJECTS);
  return u;
}
static bool drags() {
  SetCursorPos(W / 2, H / 2);
  hand(3);
  move(15, 0, 250);
  bool yes = GetAsyncKeyState(VK_LBUTTON) < 0;
  lift();
  return yes;
}
static void soak(HANDLE app, int minutes) {
  std::mt19937 random(1);
  auto pick = [&](int from, int to) { return from + (int)(random() % (unsigned)(to - from + 1)); };
  const ULONGLONG begin = GetTickCount64(), end = begin + minutes * 60000ULL;
  ULONGLONG next = begin + std::min(minutes * 6000, 300000);  // the first figures count once it has settled
  std::vector<Use> uses;
  int n = 0, stuck = 0, noDrag = 0, noSwipe = 0;
  while (GetTickCount64() < end) {
    if (WaitForSingleObject(app, 0) != WAIT_TIMEOUT) {
      DWORD code = 0;
      GetExitCodeProcess(app, &code);
      printf("  gesture %d: the program ended with %lu\n", n, code);
      return;
    }
    n++;
    SetCursorPos(W / 2, H / 2);
    std::string did;
    int fingers = pick(1, 5);
    std::vector<P> at{{32, 32}, {44, 30}, {56, 30}, {68, 33}, {40, 52}};
    land({at.begin(), at.begin() + fingers});
    did = std::to_string(fingers) + " down";
    for (int steps = pick(0, 4); steps > 0 && !down.empty(); steps--) switch (pick(0, 6)) {
        case 0:
        case 1:
        case 2: {
          int x = pick(-20, 20), y = pick(-14, 14), ms = pick(40, 500);
          did += ", move " + std::to_string(x) + " " + std::to_string(y) + " in " + std::to_string(ms);
          move(x, y, ms);
          break;
        }
        case 3: {
          double by = pick(-5, 5) / 10.0;
          std::vector<P> to;
          for (P& p : down) to.push_back({(p.x - 46) * by, (p.y - 32) * by});
          did += ", pinch";
          each(to, pick(100, 400));
          break;
        }
        case 4: {
          size_t keep = pick(0, (int)down.size() - 1);
          did += ", " + std::to_string(keep) + " stay";
          report(true, keep);
          down.resize(keep);
          if (keep) rest(pick(0, 300));
          break;
        }
        case 5:
          if (down.size() < 5) {
            did += ", one more";
            land({at[down.size()]});
          }
          break;
        case 6: {
          int ms = pick(20, 400);
          did += ", silent " + std::to_string(ms);
          wait(ms);
          break;
        }
      }
    if (n % 40 == 0) {
      did += ", unplugged";
      // Windows' own tap keeps the button down if the touchpad goes within 0.2 s of it, with MacPadify or
      // without.
      if (fingers == 1) wait(500);
      DestroySyntheticPointerDevice(pad);
      down.clear();
      wait(500);
      check(plugIn(), "the touchpad comes back");
      wait(1500);
      hand(1);
      rest(400);
    }
    if (!down.empty()) lift();
    if (!until(3000, [] { return held().empty(); })) {
      printf("  gesture %d (%s): still down after 3 s: %s\n", n, did.c_str(), held().c_str());
      if (!stuck++) CopyFileW(L"app\\MacPadifyData\\logs\\agent.log", L"pictures\\first-stuck.log", FALSE);
      INPUT up{};
      up.type = INPUT_MOUSE;
      up.mi.dwFlags = MOUSEEVENTF_LEFTUP;
      SendInput(1, &up, sizeof up);
    }
    home();
    // It still does what it is for.
    if (n % 25 == 0) {
      if (!drags() && ++noDrag) printf("  gesture %d (%s): then no drag\n", n, did.c_str());
      wait(1200);
      home();
      hand(4);
      move(-22, 0, 300);
      lift();
      if (!until(1500, [] { return desktop() == 2; }) && ++noSwipe)
        printf("  gesture %d (%s): then no swipe, desktop %d, %s\n", n, did.c_str(), desktop(), front().c_str());
      wait(500);
      home();
    }
    if (GetTickCount64() >= next) {
      Use last = use(app);
      uses.push_back(last);
      printf("  %llu min, %d gestures: %.1f MB, %lu handles, %lu GDI, %lu USER\n", (GetTickCount64() - begin) / 60000, n,
             last.mb, last.handles, last.gdi, last.user);
      fflush(stdout);
      next = GetTickCount64() + std::min(minutes * 6000, 300000);
    }
  }
  char text[200];
  sprintf_s(text, "%d gestures: a button or key stayed down %d times", n, stuck);
  check(n > 0 && stuck == 0, text);
  sprintf_s(text, "in between, the drag failed %d times and the swipe %d times", noDrag, noSwipe);
  check(noDrag == 0 && noSwipe == 0, text);
  // What a look-up or a thread leaves behind for a while comes and goes, so the least of each half counts.
  auto least = [&](size_t from, size_t to) {
    Use u = uses[from];
    for (size_t i = from; i < to; i++) {
      u.mb = std::min(u.mb, uses[i].mb);
      u.handles = std::min(u.handles, uses[i].handles);
      u.gdi = std::min(u.gdi, uses[i].gdi);
      u.user = std::min(u.user, uses[i].user);
    }
    return u;
  };
  check(uses.size() > 1, "long enough to compare");
  if (uses.size() < 2) return;
  Use first = least(0, uses.size() / 2), last = least(uses.size() / 2, uses.size());
  sprintf_s(text, "memory from %.1f to %.1f MB, handles from %lu to %lu", first.mb, last.mb, first.handles, last.handles);
  check(first.mb > 0 && last.mb - first.mb < 2 && last.handles < first.handles + 20 && last.gdi < first.gdi + 20 &&
            last.user < first.user + 20,
        text);
}

static PROCESS_INFORMATION start(const std::wstring& exe, const wchar_t* args) {
  std::wstring line = L"\"" + exe + L"\" " + args;
  STARTUPINFOW s{sizeof s};
  PROCESS_INFORMATION p{};
  if (!CreateProcessW(exe.c_str(), &line[0], 0, 0, FALSE, 0, 0, 0, &s, &p)) check(false, "the program starts");
  return p;
}

int wmain(int argc, wchar_t** argv) {
  if (argc != 2 && argc != 3) return 2;
  int minutes = argc == 3 ? _wtoi(argv[2]) : 0;
  std::wstring exe = argv[1];
  CoInitializeEx(0, COINIT_APARTMENTTHREADED);
  SetProcessDPIAware();
  W = GetSystemMetrics(SM_CXSCREEN);
  H = GetSystemMetrics(SM_CYSCREEN);
  CreateDirectoryA("pictures", 0);

  if (!plugIn()) {
    printf("no simulated touchpad: error %lu\n", GetLastError());
    return 1;
  }
  WNDCLASSW c{};
  c.lpfnWndProc = paint;
  c.lpszClassName = L"E2E";
  c.hCursor = LoadCursor(0, IDC_ARROW);
  RegisterClassW(&c);
  check(desktops(), "three desktops to swipe between");
  home();
  int before[] = {shellSetting(0x11), shellSetting(0x12)};
  printf("Windows' own swipes at the start: %d and %d\n", before[0], before[1]);

  // What ends in the middle of a swipe depends on timing, so that is done four times.
  for (int round = 0; round < (minutes ? 1 : 4); round++) {
    auto app = start(exe, L"--background");
    bool told = until(20000, [] { return shellSetting(0x11) == 0 && shellSetting(0x12) == 0; });
    check(told, "Windows goes by the changed settings at once");
    wait(3000);
    // Once a touchpad has reported a lift, MacPadify takes a short gap in its reports for a delay.
    home();
    hand(4);
    rest(400);
    lift();
    wait(500);
    if (minutes) soak(app.hProcess, minutes);
    else if (round == 0) gestures();
    check(WaitForSingleObject(app.hProcess, 0) == WAIT_TIMEOUT, "the program still runs");

    // Ending it in the middle of a swipe leaves the desktop as it is.
    home();
    hand(4);
    move(-28, 0, 350);
    auto end = start(exe, L"--uninstall");
    for (DWORD t0 = GetTickCount(); GetTickCount() - t0 < 20000 && WaitForSingleObject(end.hProcess, 0) == WAIT_TIMEOUT;) report();
    check(WaitForSingleObject(end.hProcess, 0) == WAIT_OBJECT_0, "the program ends");
    desktopIs(1, "ended in the middle of a swipe");
    lift();
    bool back = until(5000, [&] { return shellSetting(0x11) == before[0] && shellSetting(0x12) == before[1]; });
    check(back, "Windows has its own swipes back at once");
  }
  home();
  hand(4);
  move(-25, 0, 300);
  lift();
  desktopIs(2, "Windows' own swipe left");

  DestroySyntheticPointerDevice(pad);
  printf("%d failed\n", failures);
  return failures ? 1 : 0;
}
