import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sonora/theme.dart';
import 'package:sonora/widgets/common.dart';

void main() {
  testWidgets('the label of a text field stays inside of its box', (t) async {
    await t.pumpWidget(MaterialApp(navigatorKey: rootNavigator, theme: sonoraTheme(), home: const Scaffold()));
    for (final value in ['', 'Evening']) {
      final name = askName('Rename playlist', value: value);
      await t.pumpAndSettle();
      final box = t.getRect(find.byType(InputDecorator)), label = t.getRect(find.text('Name')), text = t.getRect(find.byType(EditableText));
      expect(label.top, greaterThanOrEqualTo(box.top + 4));
      expect(label.bottom, lessThanOrEqualTo(text.top));
      expect(text.bottom, lessThanOrEqualTo(box.bottom));
      await t.enterText(find.byType(TextField), 'Night');
      await t.tap(find.text('Save'));
      await t.pumpAndSettle();
      expect(await name, 'Night');
    }
  });
}
