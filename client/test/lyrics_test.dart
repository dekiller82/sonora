import 'package:flutter_test/flutter_test.dart';
import 'package:sonora/widgets/lyrics.dart';

void main() {
  test('lyrics with and without times', () {
    final timed = parseLyrics('[ar:Someone]\n[offset:500]\n[00:12.50][01:02.5]Again\n[00:05.00] <00:05.10>Hello <00:05.50>there\r\n[00:20]\n');
    expect([for (final l in timed) (l.at, l.text)], [(4500, 'Hello there'), (12000, 'Again'), (19500, ''), (62000, 'Again')]);
    final plain = parseLyrics('One\n\n[Chorus]\nTwo\n\n');
    expect([for (final l in plain) (l.at, l.text)], [(null, 'One'), (null, ''), (null, '[Chorus]'), (null, 'Two')]);
  });
}
