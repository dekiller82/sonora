import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'theme.dart';

/// On Windows the app draws its own title bar. See windows/runner/window_frame.cpp.
bool get ownTitleBar => !kIsWeb && defaultTargetPlatform == TargetPlatform.windows;

/// The order is the same in window_frame.h.
enum WindowPart { drag, control, minimize, maximize, close }

const windowChannel = MethodChannel('sonora/window');

/// The side buttons of the mouse, pressed over the title bar.
VoidCallback? onWindowBack, onWindowForward;

/// Tells Windows what a part of the window does. Areas to drag the window by can
/// contain controls. Neither counts while a dialog covers them.
class WindowArea extends StatefulWidget {
  const WindowArea(this.part, {super.key, required this.child});
  final WindowPart part;
  final Widget child;
  @override
  State<WindowArea> createState() => _WindowAreaState();
}

class _WindowAreaState extends State<WindowArea> {
  static final all = <_WindowAreaState>{};
  bool _covered = false;

  @override
  void initState() {
    super.initState();
    all.add(this);
  }

  @override
  void dispose() {
    all.remove(this);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    _covered = !(ModalRoute.isCurrentOf(context) ?? true);
    return widget.child;
  }
}

/// Keeps a strip free at the top of the window, and puts the window buttons over everything.
class WindowFrame extends StatefulWidget {
  const WindowFrame({super.key, required this.child});
  final Widget child;

  static const strip = 32.0, button = 46.0, buttons = 3 * button;
  @override
  State<WindowFrame> createState() => _WindowFrameState();
}

class _WindowFrameState extends State<WindowFrame> {
  bool _maximized = false, _active = true, _pressed = false, _tall = false;
  int _hover = -1;
  List<int> _sent = const [];

  @override
  void initState() {
    super.initState();
    if (!ownTitleBar) return;
    windowChannel.setMethodCallHandler(_call);
    WidgetsBinding.instance.addPostFrameCallback(_measure);
  }

  Future<void> _call(MethodCall c) async {
    switch (c.method) {
      case 'back':
        onWindowBack?.call();
      case 'forward':
        onWindowForward?.call();
      case 'state' when mounted:
        final [maximized, active, hover, pressed] = (c.arguments as List).cast<int>();
        setState(() {
          _maximized = maximized != 0;
          _active = active != 0;
          _hover = hover;
          _pressed = pressed != 0;
        });
    }
  }

  /// Runs after every frame, because anything may have moved. Asks for no frames itself.
  void _measure(Duration _) {
    if (!mounted) return;
    final ratio = View.of(context).devicePixelRatio;
    final parts = <int>[];
    void add(WindowPart part, Rect r) => parts.addAll([part.index, for (final v in [r.left, r.top, r.right, r.bottom]) (v * ratio).round()]);
    add(WindowPart.drag, Offset.zero & Size(MediaQuery.sizeOf(context).width, WindowFrame.strip));
    var tall = false;
    for (final a in _WindowAreaState.all) {
      final box = a.context.findRenderObject();
      if (box is! RenderBox || !box.hasSize) continue;
      tall |= a.widget.part == WindowPart.drag;
      if (!a._covered) add(a.widget.part, box.localToGlobal(Offset.zero) & box.size);
    }
    if (tall != _tall) setState(() => _tall = tall);
    if (!listEquals(parts, _sent)) {
      _sent = parts;
      unawaited(windowChannel.invokeMethod('areas', Int32List.fromList(parts)));
    }
    WidgetsBinding.instance.addPostFrameCallback(_measure);
  }

  Widget _button(WindowPart part, String name, int glyph) {
    final over = _hover == part.index, close = part == WindowPart.close;
    return WindowArea(
      part,
      child: Semantics(
        container: true,
        button: true,
        label: name,
        // Windows handles the mouse itself. This is for screen readers.
        onTap: () => windowChannel.invokeMethod(part.name),
        child: ExcludeSemantics(
          child: AnimatedContainer(
            duration: over ? Duration.zero : Motion.hover,
            width: WindowFrame.button,
            alignment: Alignment.center,
            color: !over ? const Color(0x00ffffff) : close ? Color(_pressed ? 0xfff1707a : 0xffe81123) : Color(_pressed ? 0x33ffffff : 0x1affffff),
            child: Text(
              String.fromCharCode(glyph),
              textScaler: TextScaler.noScaling,
              style: TextStyle(fontFamily: 'Segoe MDL2 Assets', fontSize: 10, height: 1, color: _active || over ? C.text : C.faint),
            ),
          ),
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    if (!ownTitleBar) return widget.child;
    final media = MediaQuery.of(context);
    const top = EdgeInsets.only(top: WindowFrame.strip);
    return Directionality(
      textDirection: TextDirection.ltr,
      child: Stack(
        fit: StackFit.expand,
        children: [
          MediaQuery(data: media.copyWith(padding: media.padding + top, viewPadding: media.viewPadding + top), child: widget.child),
          Positioned(
            top: 0,
            right: 0,
            height: _tall ? Sizes.topBar : WindowFrame.strip,
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                _button(WindowPart.minimize, 'Minimize', 0xe921),
                _maximized ? _button(WindowPart.maximize, 'Restore', 0xe923) : _button(WindowPart.maximize, 'Maximize', 0xe922),
                _button(WindowPart.close, 'Close', 0xe8bb),
              ],
            ),
          ),
        ],
      ),
    );
  }
}
