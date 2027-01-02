import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../src/rust/api/app.dart' show MixView, PlaylistInfo, SongView;
import '../src/rust/api/downloads.dart' as keep;
import '../src/rust/api/downloads.dart' show KeptPlaylist;
import '../src/rust/api/smart.dart' show SmartPlaylistInfo, deleteSmart, saveSmart;
import '../state.dart';
import '../theme.dart';
import '../widgets/artwork.dart';
import '../widgets/chapters.dart';
import '../widgets/common.dart';
import '../widgets/spoken.dart';
import 'artist.dart';
import 'smart.dart';

/// Page of an album, a playlist, the liked songs or a playlist that fills itself.
class CollectionPage extends StatefulWidget {
  const CollectionPage.album(String this.album, {super.key}) : playlist = null, liked = false, mix = null, smart = null;
  const CollectionPage.playlist(String this.playlist, {super.key}) : album = null, liked = false, mix = null, smart = null;
  const CollectionPage.liked({super.key}) : album = null, playlist = null, liked = true, mix = null, smart = null;
  const CollectionPage.mix(MixView this.mix, {super.key}) : album = null, playlist = null, liked = false, smart = null;
  const CollectionPage.smart(String this.smart, {super.key}) : album = null, playlist = null, liked = false, mix = null;
  final String? album;
  final String? playlist;
  final bool liked;
  final MixView? mix;

  /// Id of a playlist that fills itself.
  final String? smart;
  @override
  State<CollectionPage> createState() => _CollectionPageState();
}

class _CollectionPageState extends State<CollectionPage> {
  final _scroll = ScrollController();
  final _stuck = ValueNotifier(false);

  @override
  void initState() {
    super.initState();
    _scroll.addListener(() => _stuck.value = _scroll.offset > (isPhone(context) ? 250 : 190));
    if (widget.smart case final id?) attempt(() => store.fillSmart(id));
  }

  @override
  void dispose() {
    _scroll.dispose();
    _stuck.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(listenable: store, builder: (context, _) => _page(context));

  Widget _page(BuildContext context) {
    final PlaylistInfo? list = store.playlists.where((p) => p.id == widget.playlist).firstOrNull;
    final SmartPlaylistInfo? smart = store.smart.where((p) => p.id == widget.smart).firstOrNull;
    final List<SongView> songs;
    final String title, kind;
    String by = '';
    if (widget.album != null) {
      // Falls back to every copy when the album is hidden by a filter.
      songs = store.albumByKey[widget.album]?.songs ?? [for (final s in store.byKey.values) if (s.albumKey == widget.album) s];
      title = songs.firstOrNull?.album ?? 'Album';
      kind = songs.firstOrNull?.spoken ?? false ? 'Audiobook' : 'Album';
      by = songs.firstOrNull?.albumArtist ?? '';
    } else if (widget.mix case final m?) {
      songs = [for (final k in m.songs) ?store.byKey[k]];
      title = m.title;
      kind = m.about;
    } else if (widget.smart case final id?) {
      songs = [for (final k in store.smartSongs[id] ?? const <String>[]) ?store.byKey[k]];
      title = smart?.name ?? 'Smart playlist';
      kind = ['Smart playlist', if (smart?.rules case final r?) describe(r)].join(' • ');
    } else if (widget.liked) {
      songs = store.likedSongs;
      title = 'Liked Songs';
      kind = 'Playlist';
    } else {
      songs = [for (final k in list?.songs ?? const <String>[]) ?store.byKey[k]];
      title = list?.name ?? 'Playlist';
      kind = 'Playlist';
      by = list?.owner ?? '';
    }
    // Songs of a server that cannot be reached stay in the list, greyed out.
    final can = [for (final s in songs) if (s.available) s];
    final cover = songs.where((s) => s.art.isNotEmpty).firstOrNull?.picture;
    final phone = isPhone(context), spoken = songs.firstOrNull?.spoken ?? false;
    final year = songs.fold(0, (m, s) => s.year > m ? s.year : m);
    final facts = [if (widget.album != null && year > 0) '$year', count(songs.length, spoken ? 'part' : 'song'), longTime(songs.fold(0, (t, s) => t + s.durationMs))].join(' • ');
    final icon = widget.smart != null ? smartIcon : widget.liked ? Icons.favorite_rounded : (widget.album != null ? Icons.album_rounded : Icons.queue_music_rounded);
    final discs = {for (final s in songs) s.discNo < 1 ? 1 : s.discNo}.length;

    final art = DecoratedBox(
      decoration: const BoxDecoration(boxShadow: [BoxShadow(color: Color(0x80000000), offset: Offset(0, 4), blurRadius: 60)]),
      child: SizedBox.square(dimension: phone ? 220 : 188, child: widget.album == null ? Mosaic(songs, icon: icon) : Cover(cover, icon: icon)),
    );
    final artistLink = by.isEmpty
        ? const SizedBox.shrink()
        : InkWell(
            onTap: widget.album == null ? null : () => openPage(ArtistPage(songs.first.artistKey)),
            child: Text(by, style: const TextStyle(fontWeight: FontWeight.w700, fontSize: 14)),
          );
    final header = phone
        ? Padding(
            padding: const EdgeInsets.fromLTRB(16, 56, 16, 0),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Center(
                  child: ListenableBuilder(
                    listenable: _scroll,
                    builder: (_, child) {
                      final t = (_scroll.hasClients ? _scroll.offset / 220 : 0.0).clamp(0.0, 1.0);
                      return Opacity(opacity: 1 - t * .9, child: Transform.scale(scale: 1 - t * .35, alignment: Alignment.bottomCenter, child: child));
                    },
                    child: art,
                  ),
                ),
                const SizedBox(height: 20),
                Text(title, style: const TextStyle(fontSize: 24, fontWeight: FontWeight.w700)),
                const SizedBox(height: 6),
                artistLink,
                const SizedBox(height: 4),
                Text('$kind • $facts', style: const TextStyle(color: C.dim, fontSize: 13)),
              ],
            ),
          )
        : Padding(
            padding: const EdgeInsets.fromLTRB(24, 64, 24, 24),
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.end,
              children: [
                art,
                const SizedBox(width: 24),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(kind, style: const TextStyle(fontSize: 14)),
                      SizedBox(
                        height: 92,
                        child: FittedBox(
                          fit: BoxFit.scaleDown,
                          alignment: Alignment.centerLeft,
                          child: Text(title, style: const TextStyle(fontSize: 72, fontWeight: FontWeight.w800, letterSpacing: -2)),
                        ),
                      ),
                      const SizedBox(height: 4),
                      Row(children: [artistLink, if (by.isNotEmpty) const Text(' • '), Flexible(child: Text(facts, overflow: TextOverflow.ellipsis, style: const TextStyle(color: C.dim, fontSize: 14)))]),
                    ],
                  ),
                ),
              ],
            ),
          );

    final playButton = ValueListenableBuilder(
      valueListenable: store.player,
      builder: (_, p, _) {
        final here = p?.song != null && store.playingFrom == title && songs.any((s) => s.key == p!.song!.key);
        return PlayButton(
          playing: here && p!.playing,
          onTap: can.isEmpty ? null : () => here ? core.setPlaying(on_: !p!.playing) : store.playSongs(songs, from: title, smart: widget.smart),
        );
      },
    );
    final all = [for (final s in songs) s.key];
    final downloaded = can.isNotEmpty && can.every((s) => s.downloaded);
    final busy = songs.any((s) => store.downloading.contains(s.key));
    // Playlists and the liked songs can stay downloaded.
    final (server, id) = widget.liked ? ('', 'liked') : (list?.server ?? '', list?.id ?? '');
    final keeps = store.keeps(server, id);
    final shuffle = spoken ? const SizedBox.shrink() : IconButton(iconSize: 28, tooltip: 'Shuffle play', onPressed: can.isEmpty ? null : () => store.playSongs(can, shuffle: true, from: title, smart: widget.smart), icon: const Icon(Icons.shuffle_rounded));
    final actions = Padding(
      padding: EdgeInsets.symmetric(horizontal: phone ? 8 : 24, vertical: phone ? 8 : 20),
      child: Row(
        children: [
          if (!phone) ...[playButton, const SizedBox(width: 16), shuffle],
          IconButton(
            iconSize: 28,
            tooltip: keeps != null && !busy ? 'Stays downloaded. Tap to stop' : downloaded ? 'Remove download' : (busy ? (store.downloadsWait ? 'Waiting for Wi-Fi. Tap to cancel' : 'Stop downloading') : 'Download'),
            onPressed: keeps != null
                ? () => _stopKeeping(keeps, title)
                : can.isEmpty && !busy
                ? null
                : () => downloaded || busy
                      ? removeDownloads(all)
                      : id.isEmpty
                      ? download([for (final s in can) s.key])
                      : _keep(KeptPlaylist(server: server, id: id)),
            icon: busy && store.downloadsWait
                ? const Icon(Icons.schedule_rounded, color: C.dim)
                : busy
                ? const SizedBox.square(dimension: 24, child: CircularProgressIndicator(strokeWidth: 2))
                : Icon(downloaded || keeps != null ? Icons.arrow_circle_down_rounded : Icons.arrow_circle_down_outlined, color: downloaded || keeps != null ? C.accent : C.dim),
          ),
          if (smart?.rules != null) IconButton(iconSize: 28, tooltip: 'Edit rules', onPressed: () => editSmart(smart!), icon: const Icon(Icons.tune_rounded)),
          Builder(
            builder: (c) => IconButton(
              iconSize: 28,
              tooltip: 'More options',
              onPressed: () => songMenu(
                c,
                songs,
                folder: widget.album == null ? title : null,
                extra: [
                  if (widget.mix != null) (Icons.playlist_add_rounded, 'Save as a playlist', () => attempt(() => core.createPlaylist(name: title, keys: all), done: 'Playlist saved')),
                  if (smart != null) ...[
                    if (songs.isNotEmpty)
                      (Icons.playlist_add_rounded, 'Save as a normal playlist', () async {
                        final n = await askName('Save as a normal playlist', value: title);
                        if (n != null) await attempt(() => core.createPlaylist(name: n, keys: all), done: 'Playlist saved');
                      }),
                    (Icons.edit_outlined, 'Rename smart playlist', () async {
                      final n = await askName('Rename smart playlist', value: smart.name);
                      if (n != null) await attempt(() => saveSmart(server: smart.server, id: smart.id, name: n));
                    }),
                    (Icons.delete_forever_outlined, 'Delete smart playlist', () => _delete(smart.name, () => deleteSmart(server: smart.server, id: smart.id))),
                  ],
                  if (id.isNotEmpty && keeps == null) (Icons.sync_rounded, 'Keep downloaded', () => _keep(KeptPlaylist(server: server, id: id))),
                  if (keeps != null) (Icons.sync_disabled_rounded, 'Stop keeping downloaded', () => _stopKeeping(keeps, title)),
                  if (list != null && list.mine) ...[
                    for (final (n, icon, text, done) in const [
                      (1, Icons.group_outlined, 'Share with this server', 'Everyone on this server can see it now'),
                      (2, Icons.group_add_outlined, 'Let others add songs', 'Everyone on this server can change it now'),
                      (0, Icons.lock_outline_rounded, 'Make private', 'Only you can see it now'),
                    ])
                      if (n != list.sharing) (icon, text, () => attempt(() => core.savePlaylist(server: list.server, id: list.id, sharing: n), done: done)),
                    (Icons.edit_outlined, 'Rename playlist', () async {
                      final n = await askName('Rename playlist', value: list.name);
                      if (n != null) await attempt(() => core.savePlaylist(server: list.server, id: list.id, name: n));
                    }),
                    (Icons.delete_forever_outlined, 'Delete playlist', () => _delete(list.name, () => core.deletePlaylist(server: list.server, id: list.id))),
                  ],
                ],
              ),
              icon: const Icon(Icons.more_horiz_rounded),
            ),
          ),
          const Spacer(),
          if (phone) ...[shuffle, const SizedBox(width: 8), playButton, const SizedBox(width: 8)],
        ],
      ),
    );

    return CoverColor(
      picture: cover,
      builder: (context, color, _) => Material(
        color: C.panel,
        child: Stack(
          children: [
            CustomScrollView(
              controller: _scroll,
              slivers: [
                SliverToBoxAdapter(
                  child: DecoratedBox(
                    decoration: BoxDecoration(gradient: LinearGradient(begin: Alignment.topCenter, end: Alignment.bottomCenter, colors: [color, C.panel])),
                    child: SafeArea(bottom: false, child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [header, actions])),
                  ),
                ),
                if (songs.isEmpty)
                  SliverToBoxAdapter(
                    child: Padding(
                      padding: const EdgeInsets.all(32),
                      child: Text(switch (smart) {
                        null => widget.liked ? 'Songs you like will appear here.' : 'There are no songs here yet.',
                        SmartPlaylistInfo(rules: null) => 'A newer version of Sonora made this playlist. Update the app to open it.',
                        _ => store.smartSongs.containsKey(smart.id) ? 'No songs match these rules now.' : 'Finding songs…',
                      }, textAlign: TextAlign.center, style: const TextStyle(color: C.dim)),
                    ),
                  ),
                SliverPadding(
                  padding: EdgeInsets.fromLTRB(phone ? 0 : 24, 0, phone ? 0 : 24, 32),
                  sliver: SliverList.builder(
                    itemCount: songs.length,
                    itemBuilder: (context, i) {
                      final s = songs[i];
                      final row = SongRow(
                        key: ValueKey('${s.key} $i'),
                        song: s,
                        number: phone && widget.album == null ? null : (widget.album != null && s.trackNo > 0 ? s.trackNo : i + 1),
                        showCover: widget.album == null,
                        showAlbum: widget.album == null,
                        showTempo: widget.mix?.id.startsWith('tempo') ?? false,
                        onPlay: () => s.spoken ? core.play(keys: all.toList(), index: i) : store.playSongs(songs, index: i, from: title, smart: widget.smart),
                        menu: [
                          if (list != null && (list.mine || list.sharing == 2))
                            (Icons.remove_circle_outline, 'Remove from this playlist', () {
                              // By place, because a playlist can hold the same song twice.
                              final keys = all.toList()..removeAt(i);
                              attempt(() => core.savePlaylist(server: list.server, id: list.id, keys: keys));
                            }),
                        ],
                      );
                      void playAt(int ms) {
                        store.playingFrom = title;
                        core.play(keys: all.toList(), index: i, atMs: ms);
                      }

                      if (s.spoken && s.chapters.isNotEmpty) {
                        return Column(children: [if (songs.length > 1) row, ChapterList(s, onPlay: playAt)]);
                      }
                      final whole = widget.album == null || s.chapters.isEmpty ? row : Column(children: [row, MixTracks(s, open: songs.length == 1, onPlay: playAt)]);
                      final disc = s.discNo < 1 ? 1 : s.discNo;
                      if (widget.album == null || discs < 2 || (i > 0 && (songs[i - 1].discNo < 1 ? 1 : songs[i - 1].discNo) == disc)) return whole;
                      return Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [Padding(padding: const EdgeInsets.fromLTRB(16, 16, 16, 8), child: Text('Disc $disc', style: const TextStyle(color: C.dim, fontWeight: FontWeight.w700))), whole],
                      );
                    },
                  ),
                ),
              ],
            ),
            TopBar(color: color, stuck: _stuck, title: title, action: phone ? null : playButton),
          ],
        ),
      ),
    );
  }

  Future<void> _keep(KeptPlaylist k) => attempt(() async {
    await keep.keepPlaylist(playlist: k);
    say(keep.downloadsWait() ? 'Stays downloaded. The songs come on Wi-Fi.' : 'Stays downloaded. New songs come by themselves.');
  });

  Future<void> _stopKeeping(KeptPlaylist k, String title) async {
    final yes = await showDialog<bool>(
      context: context,
      useRootNavigator: true,
      builder: (c) => AlertDialog(
        title: Text('Remove the downloads of $title?'),
        content: const Text('Songs that you downloaded one by one, or that another downloaded playlist has, stay on this device.'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(c, false), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(c, true), child: const Text('Remove')),
        ],
      ),
    );
    if (yes == true) await attempt(() => keep.stopKeeping(server: k.server, id: k.id));
  }

  Future<void> _delete(String name, Future<void> Function() run) async {
    final yes = await showDialog<bool>(
      context: context,
      useRootNavigator: true,
      builder: (c) => AlertDialog(
        title: Text('Delete $name?'),
        content: const Text('The songs stay in your library.'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(c, false), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(c, true), child: const Text('Delete')),
        ],
      ),
    );
    if (yes != true) return;
    if (await attempt(run, done: 'Playlist deleted')) pages.currentState?.maybePop();
  }
}

/// Back button, and the title once the big one has scrolled away.
class TopBar extends StatelessWidget {
  const TopBar({super.key, required this.color, required this.stuck, required this.title, this.action});
  final Color color;
  final ValueNotifier<bool> stuck;
  final String title;
  final Widget? action;
  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: stuck,
    builder: (context, on, _) => AnimatedContainer(
      duration: Motion.headerTitle,
      curve: Curves.easeOut,
      color: on ? Color.lerp(color, Colors.black, .25) : color.withValues(alpha: 0),
      child: SafeArea(
        bottom: false,
        child: SizedBox(
          height: isPhone(context) ? 48 : 64,
          child: Row(
            children: [
              const SizedBox(width: 4),
              IconButton(tooltip: 'Back', color: C.text, onPressed: () => Navigator.maybePop(context), icon: const Icon(Icons.arrow_back_rounded)),
              Expanded(
                child: IgnorePointer(
                  ignoring: !on,
                  child: ExcludeSemantics(
                    excluding: !on,
                    child: AnimatedOpacity(
                      opacity: on ? 1 : 0,
                      duration: Motion.headerTitle,
                      child: Row(
                        children: [
                          if (action != null) Padding(padding: const EdgeInsets.symmetric(horizontal: 8), child: SizedBox.square(dimension: 48, child: FittedBox(child: action))),
                          Expanded(child: Text(title, maxLines: 1, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: isPhone(context) ? 16 : 24, fontWeight: FontWeight.w700))),
                          const SizedBox(width: 16),
                        ],
                      ),
                    ),
                  ),
                ),
              ),
            ],
          ),
        ),
      ),
    ),
  );
}
