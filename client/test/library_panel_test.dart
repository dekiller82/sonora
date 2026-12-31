import 'dart:io';

import 'package:flutter/gestures.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sonora/layout.dart';
import 'package:sonora/pages/browse.dart';
import 'package:sonora/shell.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/common.dart';

void main() {
  final windows = TargetPlatformVariant.only(TargetPlatform.windows);

  Future<void> show(WidgetTester t, Size size) async {
    t.view.devicePixelRatio = 1;
    t.view.physicalSize = size;
    addTearDown(t.view.reset);
    await t.pumpWidget(MaterialApp(theme: sonoraTheme(), home: const Shell()));
    await t.pumpAndSettle();
  }

  testWidgets('a mouse reaches every chip of the library', (t) async {
    layout.collapsed = false;
    layout.library = PanelLayout.usual;
    await show(t, const Size(1000, 700));
    final panel = find.byType(LibraryView);
    final first = find.descendant(of: panel, matching: find.widgetWithText(FilterPill, 'Playlists'));
    final last = find.descendant(of: panel, matching: find.widgetWithText(FilterPill, 'Songs'));
    bool inside() => t.getRect(last).right <= t.getRect(panel).right;
    expect(inside(), isFalse);

    final mouse = TestPointer(1, PointerDeviceKind.mouse)..hover(t.getCenter(first));
    await t.sendEventToBinding(mouse.scroll(const Offset(0, 600)));
    await t.pumpAndSettle();
    expect(inside(), isTrue, reason: 'wheel');
    await t.sendEventToBinding(mouse.scroll(const Offset(0, -600)));
    await t.pumpAndSettle();
    expect(inside(), isFalse);

    await t.drag(first, const Offset(-600, 0), kind: PointerDeviceKind.mouse);
    await t.pumpAndSettle();
    expect(inside(), isTrue, reason: 'drag');

    Finder arrow(String name) => find.descendant(of: panel, matching: find.byTooltip(name)).hitTestable();
    expect(arrow('Scroll right'), findsNothing);
    while (arrow('Scroll left').evaluate().isNotEmpty) {
      await t.tap(arrow('Scroll left'));
      await t.pumpAndSettle();
    }
    expect(inside(), isFalse);
    while (arrow('Scroll right').evaluate().isNotEmpty) {
      await t.tap(arrow('Scroll right'));
      await t.pumpAndSettle();
    }
    expect(inside(), isTrue, reason: 'arrows');
  }, variant: windows);

  testWidgets('the library can be resized, collapsed and comes back the same', (t) async {
    final dir = Directory.systemTemp.createTempSync('sonora');
    addTearDown(() => dir.deleteSync(recursive: true));
    await t.runAsync(() => layout.open(dir.path));
    layout.collapsed = false;
    layout.library = PanelLayout.usual;
    await show(t, const Size(1000, 700));
    double width() => t.getSize(find.byType(LibraryView)).width;
    Future<void> drag(double by) async {
      await t.drag(find.byType(ResizeHandle), Offset(by, 0), kind: PointerDeviceKind.mouse);
      await t.pumpAndSettle();
    }

    expect(width(), 300);
    await drag(80);
    expect(width(), 380);
    await drag(900);
    expect(width(), 480);
    await drag(-230);
    expect(width(), 250);
    await drag(-200);
    expect(width(), PanelLayout.rail);
    expect(find.descendant(of: find.byType(LibraryView), matching: find.text('Liked Songs')), findsNothing);

    // Written by now, and read again as after a restart.
    final again = PanelLayout();
    await t.runAsync(() async {
      await layout.save();
      await again.open(dir.path);
    });
    expect((again.library, again.collapsed), (250, true));

    await t.tap(find.byTooltip('Expand Your Library'));
    await t.pumpAndSettle();
    expect(width(), 250);
    await t.tap(find.byTooltip('Collapse Your Library'));
    await t.pumpAndSettle();
    expect(width(), PanelLayout.rail);
  }, variant: windows);
}
