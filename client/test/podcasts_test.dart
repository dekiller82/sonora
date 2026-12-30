import 'package:flutter_test/flutter_test.dart';
import 'package:sonora/pages/podcasts.dart';

void main() {
  test('notes link to pages and to moments in the episode', () {
    const text = 'Intro 0:00, guest 12:30 and 1:02:03. See https://a.example/x_(y). (https://b.example/z) At 23:59 we met, ratio 16:9.';
    final found = [for (final (a, b, link, ms) in noteLinks(text, 3800000)) (text.substring(a, b), link != null, ms)];
    expect(found, [
      ('0:00', false, 0),
      ('12:30', false, 750000),
      ('1:02:03', false, 3723000),
      ('https://a.example/x_(y)', true, null),
      ('https://b.example/z', true, null),
      ('23:59', false, 1439000),
    ]);
    expect(noteLinks('at 23:59', 600000), isEmpty);
  });
}
