#ifndef RUNNER_WINDOW_FRAME_H_
#define RUNNER_WINDOW_FRAME_H_

#include <flutter/binary_messenger.h>
#include <flutter/encodable_value.h>
#include <flutter/method_channel.h>
#include <windows.h>

#include <memory>
#include <optional>
#include <vector>

// Replaces the title bar of Windows by the one that the app draws. The other
// borders stay, and so do the shadow, resizing, snapping and the system menu,
// because Windows is told which part of the app is what.
// The other half is client/lib/window_frame.dart.
class WindowFrame {
 public:
  // Call this once the Flutter view is inside the window.
  void Attach(HWND window, HWND view, flutter::BinaryMessenger* messenger);
  void Detach();

  // Returns a value for messages that need no other handling.
  std::optional<LRESULT> HandleMessage(HWND window, UINT message,
                                       WPARAM wparam, LPARAM lparam);

 private:
  // The order is the same in window_frame.dart.
  enum Part { kNone = -1, kDrag, kControl, kMinimize, kMaximize, kClose };
  struct Area {
    Part part;
    RECT rect;
  };

  static LRESULT CALLBACK ViewProc(HWND view, UINT message, WPARAM wparam,
                                   LPARAM lparam);
  Part PartAt(POINT point) const;
  LRESULT HitTest(HWND window, WPARAM wparam, LPARAM lparam) const;
  void SetButton(Part hover, Part pressed);
  void SendState();
  void Press(Part button);
  void ShowMenu(HWND window, LPARAM lparam);

  HWND window_ = nullptr;
  HWND view_ = nullptr;
  WNDPROC view_proc_ = nullptr;
  std::unique_ptr<flutter::MethodChannel<flutter::EncodableValue>> channel_;
  std::vector<Area> areas_;
  bool maximized_ = false;
  bool active_ = true;
  Part hover_ = kNone;
  Part pressed_ = kNone;
};

#endif  // RUNNER_WINDOW_FRAME_H_
