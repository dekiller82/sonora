import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sonora/history.dart';
import 'package:sonora/pages/browse.dart';
import 'package:sonora/shell.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/common.dart';
import 'package:sonora/window_frame.dart';

void main() {
  final windows = TargetPlatformVariant.only(TargetPlatform.windows);
  final linux = TargetPlatformVariant.only(TargetPlatform.linux);
  late List<int> areas;

  Future<void> show(WidgetTester t, Size size, {Widget? home, double ratio = 1}) async {
    t.view.devicePixelRatio = ratio;
    t.view.physicalSize = size * ratio;
    addTearDown(t.view.reset);
    t.binding.defaultBinaryMessenger.setMockMethodCallHandler(windowChannel, (c) async {
      if (c.method == 'areas') areas = List.of(c.arguments as List<int>);
      return null;
    });
    areas = [];
    await t.pumpWidget(WindowFrame(child: MaterialApp(navigatorKey: rootNavigator, theme: sonoraTheme(), home: home ?? const Shell())));
    await t.pumpAndSettle();
  }

  /// What Windows answers for a point, as in window_frame.cpp.
  WindowPart? at(double x, double y) {
    var best = -1;
    for (var i = 0; i < areas.length; i += 5) {
      final [part, l, top, r, b] = areas.sublist(i, i + 5);
      if (x >= l && x < r && y >= top && y < b && part > best) best = part;
    }
    return best < 0 ? null : WindowPart.values[best];
  }

  Widget page(String name) => Center(child: Text(name));
  final back = find.byTooltip('Go back'), forward = find.byTooltip('Go forward');
  bool on(Finder arrow) => (find.ancestor(of: arrow, matching: find.byType(IconButton)).evaluate().single.widget as IconButton).onPressed != null;

  for (final width in [720.0, 899.0, 900.0, 1280.0, 2560.0]) {
    testWidgets('one bar with everything in it at $width', (t) async {
      await show(t, Size(width, 700));
      if (width >= 900) expect(t.getRect(find.byType(LibraryView)).top, Sizes.topBar);
      expect(at(width - 1, 0), WindowPart.close);
      expect(at(width - 1, 63), WindowPart.close);
      expect(at(width - 47, 32), WindowPart.maximize);
      expect(at(width - 93, 32), WindowPart.minimize);
      expect(at(30, 32), WindowPart.drag);
      expect(at(width / 2, 200), null);
      Offset c(Finder f) => t.getCenter(f);
      for (final f in [find.byType(SearchField), back, find.byTooltip('Listening stats'), find.byTooltip('Servers and settings')]) {
        expect(at(c(f).dx, c(f).dy), WindowPart.control);
        expect(t.getRect(f).right, lessThanOrEqualTo(width - WindowFrame.buttons));
      }
      expect(t.getSize(find.byType(SearchField)).width, greaterThanOrEqualTo(150));
      if (width >= 1280) {
        final home = find.descendant(of: find.byType(NavigationToolbar), matching: find.byIcon(Icons.home_rounded));
        expect((t.getCenter(home).dx - 24 + t.getRect(find.byType(SearchField)).right) / 2, closeTo(width / 2, 1));
      }
    }, variant: windows);
  }

  testWidgets('areas are in pixels of the screen', (t) async {
    await show(t, const Size(1280, 700), ratio: 1.5);
    expect(at(1280 * 1.5 - 1, 95), WindowPart.close);
    expect(at(1280 * 1.5 - 1, 96), null);
  }, variant: windows);

  testWidgets('small windows and other pages keep a strip to drag', (t) async {
    await show(t, const Size(500, 700));
    expect(at(100, 31), WindowPart.drag);
    expect(at(100, 32), null);
    expect(at(499, 31), WindowPart.close);
    expect(t.getRect(find.byTooltip('Servers and settings')).top, greaterThanOrEqualTo(WindowFrame.strip));
    await show(t, const Size(1280, 700), home: const SizedBox());
    expect(at(600, 10), WindowPart.drag);
    expect(at(600, 40), null);
  }, variant: windows);

  testWidgets('a dialog covers the bar, but not the window buttons', (t) async {
    await show(t, const Size(1280, 700));
    showDialog<void>(context: rootNavigator.currentContext!, builder: (_) => const Dialog(child: Text('Hello')));
    await t.pumpAndSettle();
    expect(at(30, 50), null);
    expect(at(640, 10), WindowPart.drag);
    expect(at(1279, 50), WindowPart.close);
  }, variant: windows);

  testWidgets('other systems keep their title bar', (t) async {
    await show(t, const Size(1280, 700));
    expect(areas, isEmpty);
    expect(t.getRect(find.byTooltip('Servers and settings')).right, 1280 - 16);
    expect(back, findsOneWidget);
  }, variant: linux);

  testWidgets('back and forward follow the pages', (t) async {
    await show(t, const Size(1280, 700));
    expect((on(back), on(forward)), (false, false));
    openPage(page('one'));
    openPage(page('two'));
    await t.pumpAndSettle();
    await t.tap(back);
    await t.pumpAndSettle();
    expect(find.text('one'), findsOneWidget);
    expect((on(back), on(forward)), (true, true));

    // Home drops the pages, and back brings them again.
    history.go(0);
    await t.pumpAndSettle();
    expect(find.text('one'), findsNothing);
    expect(on(forward), false);
    history.back();
    await t.pumpAndSettle();
    expect(find.text('one'), findsOneWidget);

    // A page with its own back button.
    pages.currentState!.pop();
    await t.pumpAndSettle();
    expect((on(back), on(forward)), (false, true));
    await t.tap(forward);
    await t.pumpAndSettle();
    expect(find.text('one'), findsOneWidget);
    history.go(1);
    await t.pumpAndSettle();
    expect(find.byType(SearchPage), findsOneWidget);
    history.back();
    await t.pumpAndSettle();
    expect(find.text('one'), findsOneWidget);
    expect(find.byType(SearchPage, skipOffstage: false), findsNothing);
  }, variant: windows);

  testWidgets('keys and mouse buttons go back and forward', (t) async {
    await show(t, const Size(1280, 700));
    openPage(page('one'));
    await t.pumpAndSettle();
    Future<void> key(LogicalKeyboardKey k) async {
      await t.sendKeyDownEvent(LogicalKeyboardKey.altLeft);
      await t.sendKeyEvent(k);
      await t.sendKeyUpEvent(LogicalKeyboardKey.altLeft);
      await t.pumpAndSettle();
    }

    Future<void> mouse(int button) async {
      final g = await t.startGesture(const Offset(640, 300), kind: PointerDeviceKind.mouse, buttons: button);
      await g.up();
      await t.pumpAndSettle();
    }

    await key(LogicalKeyboardKey.arrowLeft);
    expect(find.text('one'), findsNothing);
    await key(LogicalKeyboardKey.arrowRight);
    expect(find.text('one'), findsOneWidget);
    await mouse(kBackMouseButton);
    expect(find.text('one'), findsNothing);
    await mouse(kForwardMouseButton);
    expect(find.text('one'), findsOneWidget);
    onWindowBack!();
    await t.pumpAndSettle();
    expect(find.text('one'), findsNothing);
  }, variant: windows);
}
