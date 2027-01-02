import 'package:material_ui/material_ui.dart';

/// Colours, sizes and timings in one place, so they are easy to tune.
abstract final class C {
  static const window = Color(0xff000000);
  static const panel = Color(0xff121212);
  static const raised = Color(0xff1f1f1f);
  static const raisedHover = Color(0xff2a2a2a);
  static const menu = Color(0xff282828);
  static const text = Color(0xffffffff);
  static const dim = Color(0xffb3b3b3);
  static const faint = Color(0xff7c7c7c);
  static const accent = Color(0xffff8a4c);
  static const onAccent = Color(0xff1b0d04);
  static const error = Color(0xfff3727f);
  static const artwork = Color(0xff333333);
}

abstract final class Motion {
  static const standard = Cubic(0.3, 0, 0, 1);
  static const enter = Cubic(0, 0, 0.2, 1);
  static const exit = Cubic(0.8, 0, 1, 1);
  static const hover = Duration(milliseconds: 150);
  static const cardHover = Duration(milliseconds: 200);
  static const pageIn = Duration(milliseconds: 250);
  static const pageOut = Duration(milliseconds: 200);
  static const press = Duration(milliseconds: 100);
  static const playerOpen = Duration(milliseconds: 300);
  static const playerClose = Duration(milliseconds: 250);
  static const coverColor = Duration(milliseconds: 400);
  static const waveIn = Duration(milliseconds: 300);
  static const headerTitle = Duration(milliseconds: 250);
}

abstract final class Sizes {
  static const playerBar = 88.0;
  static const topBar = 64.0;
  static const gap = 8.0;
  static const sidePanel = 300.0;
  static const miniPlayer = 56.0;
  static const phoneBar = 64.0;

  /// Narrower windows get the phone layout.
  static const phoneWidth = 720.0;
  static const rightPanelWidth = 1120.0;
}

ThemeData sonoraTheme() {
  final scheme = ColorScheme.fromSeed(
    seedColor: C.accent,
    brightness: Brightness.dark,
    surface: C.panel,
    primary: C.accent,
    onPrimary: C.onAccent,
    error: C.error,
  );
  final base = ThemeData(colorScheme: scheme, fontFamily: 'Figtree', useMaterial3: true);
  return base.copyWith(
    scaffoldBackgroundColor: C.window,
    splashFactory: NoSplash.splashFactory,
    highlightColor: Colors.white.withValues(alpha: .05),
    hoverColor: Colors.white.withValues(alpha: .08),
    textTheme: base.textTheme.apply(bodyColor: C.text, displayColor: C.text),
    iconTheme: const IconThemeData(color: C.dim, size: 24),
    popupMenuTheme: PopupMenuThemeData(
      color: C.menu,
      elevation: 12,
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(4)),
      textStyle: const TextStyle(fontFamily: 'Figtree', fontSize: 14, color: C.text),
    ),
    dialogTheme: const DialogThemeData(constraints: BoxConstraints(minWidth: 280, maxWidth: 480), backgroundColor: C.menu),
    bottomSheetTheme: const BottomSheetThemeData(backgroundColor: C.raised, showDragHandle: true, modalBarrierColor: Color(0x99000000)),
    snackBarTheme: SnackBarThemeData(
      behavior: SnackBarBehavior.floating,
      backgroundColor: C.text,
      contentTextStyle: const TextStyle(fontFamily: 'Figtree', color: Colors.black, fontWeight: FontWeight.w600),
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(8)),
    ),
    tooltipTheme: const TooltipThemeData(
      waitDuration: Duration(milliseconds: 500),
      decoration: BoxDecoration(color: C.menu, borderRadius: BorderRadius.all(Radius.circular(4))),
      textStyle: TextStyle(fontFamily: 'Figtree', color: C.text, fontSize: 13),
    ),
    inputDecorationTheme: InputDecorationThemeData(
      filled: true,
      fillColor: C.raisedHover,
      // An outline would have the label on its edge, half outside of the box.
      border: UnderlineInputBorder(borderRadius: BorderRadius.circular(8), borderSide: BorderSide.none),
    ),
    filledButtonTheme: FilledButtonThemeData(
      style: FilledButton.styleFrom(
        backgroundColor: C.accent,
        foregroundColor: C.onAccent,
        minimumSize: const Size(64, 48),
        textStyle: const TextStyle(fontFamily: 'Figtree', fontWeight: FontWeight.w700, fontSize: 16),
      ),
    ),
    scrollbarTheme: ScrollbarThemeData(
      thumbColor: WidgetStatePropertyAll(Colors.white.withValues(alpha: .3)),
      radius: Radius.zero,
      thickness: const WidgetStatePropertyAll(8),
    ),
  );
}
