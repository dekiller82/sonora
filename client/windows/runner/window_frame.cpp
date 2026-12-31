#include "window_frame.h"

#include <flutter/standard_method_codec.h>
#include <shellapi.h>
#include <windowsx.h>

#include <cstdint>

namespace {

constexpr wchar_t kFrameProperty[] = L"SonoraWindowFrame";

int BorderHeight(HWND window) {
  UINT dpi = GetDpiForWindow(window);
  return GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) +
         GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi);
}

// A maximized window must leave a line free for a taskbar that hides itself,
// or the mouse can't bring it back.
void LeaveRoomForTaskbar(HWND window, RECT* client) {
  APPBARDATA bar{sizeof(bar)};
  if (!(SHAppBarMessage(ABM_GETSTATE, &bar) & ABS_AUTOHIDE)) return;
  MONITORINFO monitor{sizeof(monitor)};
  if (!GetMonitorInfo(MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST),
                      &monitor)) {
    return;
  }
  auto hidden_at = [&](UINT edge) {
    APPBARDATA data{sizeof(data)};
    data.uEdge = edge;
    data.rc = monitor.rcMonitor;
    return SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &data) != 0;
  };
  const RECT& screen = monitor.rcMonitor;
  if (client->top <= screen.top && hidden_at(ABE_TOP)) {
    client->top = screen.top + 2;
  }
  if (client->bottom >= screen.bottom && hidden_at(ABE_BOTTOM)) {
    client->bottom = screen.bottom - 2;
  }
  if (client->left <= screen.left && hidden_at(ABE_LEFT)) {
    client->left = screen.left + 2;
  }
  if (client->right >= screen.right && hidden_at(ABE_RIGHT)) {
    client->right = screen.right - 2;
  }
}

}  // namespace

void WindowFrame::Attach(HWND window, HWND view,
                         flutter::BinaryMessenger* messenger) {
  window_ = window;
  view_ = view;
  channel_ = std::make_unique<flutter::MethodChannel<flutter::EncodableValue>>(
      messenger, "sonora/window", &flutter::StandardMethodCodec::GetInstance());
  channel_->SetMethodCallHandler([this](const auto& call, auto result) {
    if (call.method_name() == "areas") {
      const auto* v = call.arguments()
                          ? std::get_if<std::vector<int32_t>>(call.arguments())
                          : nullptr;
      if (!v) return result->Error("arguments");
      areas_.clear();
      for (size_t i = 0; i + 4 < v->size(); i += 5) {
        areas_.push_back({static_cast<Part>((*v)[i]),
                          {(*v)[i + 1], (*v)[i + 2], (*v)[i + 3], (*v)[i + 4]}});
      }
    } else if (call.method_name() == "minimize") {
      Press(kMinimize);
    } else if (call.method_name() == "maximize") {
      Press(kMaximize);
    } else if (call.method_name() == "close") {
      Press(kClose);
    } else {
      return result->NotImplemented();
    }
    result->Success();
  });

  // The view covers the whole window and gets the mouse first.
  SetProp(view_, kFrameProperty, this);
  view_proc_ = reinterpret_cast<WNDPROC>(SetWindowLongPtr(
      view_, GWLP_WNDPROC, reinterpret_cast<LONG_PTR>(&ViewProc)));
}

void WindowFrame::Detach() {
  if (view_) {
    SetWindowLongPtr(view_, GWLP_WNDPROC,
                     reinterpret_cast<LONG_PTR>(view_proc_));
    RemoveProp(view_, kFrameProperty);
  }
  channel_ = nullptr;
  window_ = view_ = nullptr;
}

LRESULT CALLBACK WindowFrame::ViewProc(HWND view, UINT message, WPARAM wparam,
                                       LPARAM lparam) {
  auto* frame = static_cast<WindowFrame*>(GetProp(view, kFrameProperty));
  if (!frame) return DefWindowProc(view, message, wparam, lparam);
  if (message == WM_NCHITTEST &&
      frame->HitTest(frame->window_, wparam, lparam) != HTCLIENT) {
    return HTTRANSPARENT;  // Windows asks the window under the view.
  }
  return CallWindowProc(frame->view_proc_, view, message, wparam, lparam);
}

WindowFrame::Part WindowFrame::PartAt(POINT point) const {
  Part found = kNone;
  for (const Area& a : areas_) {
    // Buttons and controls lie on top of the areas to drag.
    if (PtInRect(&a.rect, point) && a.part > found) found = a.part;
  }
  return found;
}

LRESULT WindowFrame::HitTest(HWND window, WPARAM wparam, LPARAM lparam) const {
  LRESULT hit = DefWindowProc(window, WM_NCHITTEST, wparam, lparam);
  RECT bounds;
  GetWindowRect(window, &bounds);
  POINT point{GET_X_LPARAM(lparam), GET_Y_LPARAM(lparam)};
  // The other borders lie outside the view.
  if (hit != HTCLIENT && hit != HTCAPTION) return hit;
  if (!IsZoomed(window) && point.y < bounds.top + BorderHeight(window)) {
    return HTTOP;
  }
  ScreenToClient(window, &point);
  switch (PartAt(point)) {
    case kDrag:
      return HTCAPTION;
    case kMinimize:
      return HTMINBUTTON;
    case kMaximize:
      return HTMAXBUTTON;  // Windows 11 shows its snap layouts for this one.
    case kClose:
      return HTCLOSE;
    default:
      return HTCLIENT;
  }
}

void WindowFrame::SetButton(Part hover, Part pressed) {
  if (hover == hover_ && pressed == pressed_) return;
  hover_ = hover;
  pressed_ = pressed;
  SendState();
}

void WindowFrame::SendState() {
  if (!channel_) return;
  channel_->InvokeMethod(
      "state", std::make_unique<flutter::EncodableValue>(std::vector<int32_t>{
                   maximized_, active_, hover_, pressed_ != kNone}));
}

void WindowFrame::Press(Part button) {
  WPARAM command = button == kMinimize   ? SC_MINIMIZE
                   : button == kClose    ? SC_CLOSE
                   : IsZoomed(window_)   ? SC_RESTORE
                                         : SC_MAXIMIZE;
  PostMessage(window_, WM_SYSCOMMAND, command, 0);
}

void WindowFrame::ShowMenu(HWND window, LPARAM lparam) {
  HMENU menu = GetSystemMenu(window, FALSE);
  if (!menu) return;
  bool zoomed = IsZoomed(window);
  auto enable = [&](UINT item, bool on) {
    EnableMenuItem(menu, item, MF_BYCOMMAND | (on ? MF_ENABLED : MF_GRAYED));
  };
  enable(SC_RESTORE, zoomed);
  enable(SC_MOVE, !zoomed);
  enable(SC_SIZE, !zoomed);
  enable(SC_MINIMIZE, true);
  enable(SC_MAXIMIZE, !zoomed);
  SetMenuDefaultItem(menu, SC_CLOSE, FALSE);
  UINT side = GetSystemMetrics(SM_MENUDROPALIGNMENT) ? TPM_RIGHTALIGN
                                                     : TPM_LEFTALIGN;
  int command = TrackPopupMenu(menu, TPM_RETURNCMD | side, GET_X_LPARAM(lparam),
                               GET_Y_LPARAM(lparam), 0, window, nullptr);
  if (command) PostMessage(window, WM_SYSCOMMAND, command, 0);
}

std::optional<LRESULT> WindowFrame::HandleMessage(HWND window, UINT message,
                                                  WPARAM wparam,
                                                  LPARAM lparam) {
  auto button = [&] {
    return wparam == HTMINBUTTON   ? kMinimize
           : wparam == HTMAXBUTTON ? kMaximize
           : wparam == HTCLOSE     ? kClose
                                   : kNone;
  };
  switch (message) {
    case WM_NCCALCSIZE: {
      if (IsIconic(window)) return std::nullopt;
      // In both forms of the message this is the first rectangle.
      RECT* rect = reinterpret_cast<RECT*>(lparam);
      LONG top = rect->top;
      LRESULT result = DefWindowProc(window, message, wparam, lparam);
      if (result != 0) return result;
      rect->top = top;
      if (IsZoomed(window)) {
        // A maximized window sticks out of the screen by its borders.
        rect->top += BorderHeight(window);
        LeaveRoomForTaskbar(window, rect);
      }
      return 0;
    }

    case WM_NCHITTEST:
      return HitTest(window, wparam, lparam);

    case WM_NCMOUSEMOVE: {
      Part over = button();
      if (over != kNone) {
        TRACKMOUSEEVENT track{sizeof(track), TME_LEAVE | TME_NONCLIENT, window,
                              0};
        TrackMouseEvent(&track);
      }
      SetButton(over, over == pressed_ ? pressed_ : kNone);
      if (over != kNone) return 0;
      break;
    }

    case WM_NCMOUSELEAVE:
      SetButton(kNone, kNone);
      break;

    // Windows would draw its old buttons if it saw these.
    case WM_NCLBUTTONDOWN:
    case WM_NCLBUTTONDBLCLK:
      if (button() == kNone) break;
      SetButton(button(), button());
      return 0;

    case WM_NCLBUTTONUP: {
      Part released = button();
      if (released == kNone) break;
      bool click = released == pressed_;
      SetButton(click ? kNone : released, kNone);
      if (click) Press(released);
      return 0;
    }

    case WM_NCRBUTTONUP:
      if (wparam != HTCAPTION) break;
      ShowMenu(window, lparam);
      return 0;

    case WM_NCXBUTTONUP:
      if (channel_) {
        channel_->InvokeMethod(
            GET_XBUTTON_WPARAM(wparam) == XBUTTON1 ? "back" : "forward",
            nullptr);
      }
      return TRUE;

    case WM_SIZE:
      if (wparam != SIZE_MINIMIZED &&
          maximized_ != (wparam == SIZE_MAXIMIZED)) {
        maximized_ = wparam == SIZE_MAXIMIZED;
        SendState();
      }
      break;

    case WM_NCACTIVATE:
      if (active_ != (wparam != FALSE)) {
        active_ = wparam != FALSE;
        SendState();
      }
      break;
  }
  return std::nullopt;
}
