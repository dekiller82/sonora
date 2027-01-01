import 'package:material_ui/material_ui.dart';

import '../state.dart';
import '../theme.dart';
import '../widgets/artwork.dart';
import '../widgets/common.dart';
import 'browse.dart';
import 'collection.dart';
import 'podcasts.dart';

class ArtistPage extends StatefulWidget {
  const ArtistPage(this.artist, {super.key});
  final String artist;
  @override
  State<ArtistPage> createState() => _ArtistPageState();
}

class _ArtistPageState extends State<ArtistPage> {
  final _stuck = ValueNotifier(false);
  @override
  void dispose() {
    _stuck.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => widget.artist.startsWith('show-') ? ShowPage(widget.artist) : ListenableBuilder(
    listenable: store,
    builder: (context, _) {
      final a = store.artists.followedBy(store.authors).where((a) => a.key == widget.artist).firstOrNull;
      final songs = [for (final x in a?.albums ?? const <Album>[]) ...x.songs];
      final name = a?.name ?? 'Artist';
      final phone = isPhone(context), side = phone ? 16.0 : 24.0;
      final cover = a?.picture ?? a?.albums.first.cover.picture;
      final play = PlayButton(playing: false, onTap: songs.isEmpty ? null : () => store.playSongs(songs, from: name));
      // Other artists' albums where this artist plays along.
      final also = <Album>[
        if (a != null)
          for (final x in store.albums)
            if (x.first.artistKey != a.key && x.songs.any((s) => s.artist.toLowerCase().contains(a.name.toLowerCase()))) x,
      ];
      return CoverColor(
        picture: cover,
        builder: (context, color, _) => Material(
          color: C.panel,
          child: Stack(
            children: [
              NotificationListener<ScrollUpdateNotification>(
                onNotification: (n) {
                  if (n.metrics.axis == Axis.vertical) _stuck.value = n.metrics.pixels > 220;
                  return false;
                },
                child: CustomScrollView(
                  slivers: [
                    SliverToBoxAdapter(
                      child: Container(
                        decoration: BoxDecoration(gradient: LinearGradient(begin: Alignment.topCenter, end: Alignment.bottomCenter, colors: [color, color.withValues(alpha: 0)])),
                        padding: EdgeInsets.fromLTRB(side, 80, side, 16),
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            Cover(cover, size: phone ? 120 : 160, round: true, icon: Icons.person_rounded),
                            const SizedBox(height: 16),
                            FittedBox(fit: BoxFit.scaleDown, child: Text(name, style: TextStyle(fontSize: phone ? 40 : 80, fontWeight: FontWeight.w800, letterSpacing: -1.5))),
                            Text('${count(a?.albums.length ?? 0, 'album')} • ${count(songs.length, 'song')}', style: const TextStyle(color: C.dim)),
                            const SizedBox(height: 16),
                            Row(
                              children: [
                                play,
                                const SizedBox(width: 16),
                                IconButton(iconSize: 28, tooltip: 'Shuffle play', onPressed: songs.isEmpty ? null : () => store.playSongs(songs, shuffle: true, from: name), icon: const Icon(Icons.shuffle_rounded)),
                                Builder(builder: (c) => IconButton(iconSize: 28, tooltip: 'More options', onPressed: () => songMenu(c, songs, folder: name), icon: const Icon(Icons.more_horiz_rounded))),
                              ],
                            ),
                          ],
                        ),
                      ),
                    ),
                    if (songs.isNotEmpty) ...[
                      const SliverToBoxAdapter(child: ShelfTitle('Songs')),
                      SliverPadding(
                        padding: EdgeInsets.symmetric(horizontal: phone ? 0 : 24),
                        sliver: SliverList.builder(
                          itemCount: songs.length.clamp(0, 5),
                          itemBuilder: (_, i) => SongRow(song: songs[i], number: i + 1, onPlay: () => store.playSongs(songs, index: i, from: name)),
                        ),
                      ),
                    ],
                    if (a != null) SliverToBoxAdapter(child: Shelf('Albums', [for (final x in a.albums) albumCard(x)])),
                    if (also.isNotEmpty) SliverToBoxAdapter(child: Shelf('Appears on', [for (final x in also) albumCard(x)])),
                    const SliverToBoxAdapter(child: SizedBox(height: 32)),
                  ],
                ),
              ),
              TopBar(color: color, stuck: _stuck, title: name, action: phone ? null : play),
            ],
          ),
        ),
      );
    },
  );
}
