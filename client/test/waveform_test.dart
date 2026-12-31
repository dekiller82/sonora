import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:sonora/widgets/waveform.dart';

void main() {
  test('bars show the average, not the loudest moment', () {
    // One loud slice in every ten, then a part that is loud throughout.
    final wave = Uint8List.fromList([for (var i = 0; i < 1000; i++) i >= 500 || i % 10 == 0 ? 200 : 40]);
    final bars = waveBars(wave, 100);
    expect(bars.first, closeTo(.28, .001));
    expect(bars.last, 1);
    expect(waveBars(wave, 3000).length, 3000);
    expect(waveBars(Uint8List(1000), 50), everyElement(0));
    expect(waveBars(null, 5), everyElement(0));
  });
}
