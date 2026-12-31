import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:sonora/pages/sound.dart';
import 'package:sonora/src/rust/frb_generated.dart';
import 'package:sonora/theme.dart';

class _Core extends Fake implements RustLibApi {
  int limit = 2000;

  @override
  int crateApiCacheSongCache() => limit;
  @override
  Future<int> crateApiCacheSongCacheUsed() async => limit == 0 ? 0 : 340;
  @override
  Future<void> crateApiCacheSetSongCache({required int mb}) async => limit = mb;
}

void main() {
  testWidgets('played songs can be kept up to a size or not at all', (t) async {
    final core = _Core();
    RustLib.initMock(api: core);
    await t.pumpWidget(MaterialApp(theme: sonoraTheme(), home: const Scaffold(body: SongCacheSetting())));
    await t.pumpAndSettle();
    expect(find.text('Playing them again uses no data, 340 MB in use'), findsOneWidget);

    await t.tap(find.text('2 GB'));
    await t.pumpAndSettle();
    await t.tap(find.text('Off').last);
    await t.pumpAndSettle();
    expect(core.limit, 0);
    expect(find.text('Playing a song again streams it again'), findsOneWidget);
  });
}
