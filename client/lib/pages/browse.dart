import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../layout.dart';
import '../src/rust/api/app.dart' as core;
import '../src/rust/api/app.dart' show Picture, ServerView, SongView;
import '../src/rust/api/podcasts.dart' show EpisodeList;
import '../podcast_state.dart';
import '../state.dart';
import '../theme.dart';
import '../widgets/artwork.dart';
import '../widgets/common.dart';
import '../widgets/player.dart';
import '../widgets/sideways.dart';
import '../widgets/sort.dart';
import '../widgets/tempo.dart';
import 'artist.dart';
import 'collection.dart';
import 'podcasts.dart';
import 'servers.dart';
import 'smart.dart';
import 'stats.dart';

/// Filters for the combined library. They apply everywhere until switched off.
class FilterRow extends StatelessWidget {
  const FilterRow({super.key, this.padding = EdgeInsets.zero});
  final EdgeInsets padding;
  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: store,
    builder: (_, _) => Sideways(builder: (c) => SingleChildScrollView(
      controller: c,
      scrollDirection: Axis.horizontal,
      padding: padding,
      child: Row(
        spacing: 8,
        children: [
          FilterPill('Music', on: !store.audiobooks, onTap: () => store.setFilter(() => store.audiobooks = false)),
          FilterPill('Audiobooks', on: store.audiobooks, onTap: () => store.setFilter(() => store.audiobooks = true)),
          FilterPill('Podcasts', on: false, onTap: () => openPage(const PodcastsPage())),
          Container(width: 1, height: 20, color: C.raisedHover),
          FilterPill('Lossless', on: store.losslessOnly, onTap: () => store.setFilter(() => store.losslessOnly = !store.losslessOnly)),
          FilterPill('Downloaded', on: store.downloadedOnly, onTap: () => store.setFilter(() => store.downloadedOnly = !store.downloadedOnly)),
          if (!store.audiobooks && (store.hasTempo || store.tempo.on)) FilterPill(store.tempo.label, on: store.tempo.on, onTap: () => pickTempo(context)),
          if (store.servers.length > 1)
            for (final s in store.servers)
              FilterPill(
                s.name,
                on: store.onServers.contains(s.id),
                onTap: () => store.setFilter(() => store.onServers.contains(s.id) ? store.onServers.remove(s.id) : store.onServers.add(s.id)),
              ),
        ],
      ),
    )),
  );
}

/// Why the songs of a server are missing.
String serverProblem(ServerView s) => '${s.name}: ${s.problem == 'Connecting' ? 'connecting' : s.problem}${s.away && s.tracks > 0 ? ' Its songs are hidden until it is back.' : ''}';

class ShelfTitle extends StatelessWidget {
  const ShelfTitle(this.text, {super.key, this.onAll});
  final String text;
  final VoidCallback? onAll;
  @override
  Widget build(BuildContext context) => Padding(
    padding: EdgeInsets.fromLTRB(isPhone(context) ? 16 : 24, 24, 16, 12),
    child: Row(
      children: [
        Expanded(child: Text(text, style: const TextStyle(fontSize: 24, fontWeight: FontWeight.w700))),
        if (onAll != null) TextButton(onPressed: onAll, child: const Text('Show all', style: TextStyle(color: C.dim, fontWeight: FontWeight.w700))),
      ],
    ),
  );
}

class Shelf extends StatelessWidget {
  const Shelf(this.title, this.cards, {super.key, this.all});
  final String title;
  final List<Widget> cards;
  final List<Widget> Function()? all;
  @override
  Widget build(BuildContext context) {
    if (cards.isEmpty) return const SizedBox.shrink();
    final phone = isPhone(context);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        ShelfTitle(title, onAll: all == null ? null : () => openPage(GridPage(title, all!))),
        SizedBox(
          height: phone ? 200 : 248,
          child: Sideways(chips: false, builder: (c) => ListView.separated(
            controller: c,
            scrollDirection: Axis.horizontal,
            padding: EdgeInsets.symmetric(horizontal: phone ? 16 : 12),
            itemCount: cards.length,
            separatorBuilder: (_, _) => SizedBox(width: phone ? 16 : 0),
            itemBuilder: (_, i) => SizedBox(width: phone ? 152 : 196, child: cards[i]),
          )),
        ),
      ],
    );
  }
}

class GridPage extends StatelessWidget {
  const GridPage(this.title, this.cards, {super.key});
  final String title;
  final List<Widget> Function() cards;
  @override
  Widget build(BuildContext context) => Material(
    color: C.panel,
    child: SafeArea(
      bottom: false,
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Padding(
            padding: const EdgeInsets.all(8),
            child: Row(children: [const BackButton(), Text(title, style: const TextStyle(fontSize: 24, fontWeight: FontWeight.w700))]),
          ),
          Expanded(child: ListenableBuilder(listenable: store, builder: (_, _) => CardGrid(cards()))),
        ],
      ),
    ),
  );
}

class CardGrid extends StatelessWidget {
  const CardGrid(this.cards, {super.key});
  final List<Widget> cards;
  @override
  Widget build(BuildContext context) {
    final phone = isPhone(context);
    return GridView.builder(
      padding: EdgeInsets.all(phone ? 16 : 12),
      gridDelegate: SliverGridDelegateWithMaxCrossAxisExtent(maxCrossAxisExtent: phone ? 190 : 210, childAspectRatio: phone ? .8 : .77, crossAxisSpacing: phone ? 16 : 0, mainAxisSpacing: phone ? 16 : 0),
      itemCount: cards.length,
      itemBuilder: (_, i) => cards[i],
    );
  }
}

class HomePage extends StatelessWidget {
  const HomePage({super.key});
  @override
  Widget build(BuildContext context) => Material(
    color: C.panel,
    child: ListenableBuilder(
      listenable: store,
      builder: (context, _) {
        final phone = isPhone(context), side = phone ? 16.0 : 24.0;
        final recent = store.albums.toList()..sort((a, b) => b.added.compareTo(a.added));
        final tiles = <Widget>[
          if (!store.audiobooks) _Tile(title: 'Liked Songs', icon: Icons.favorite_rounded, open: () => openPage(const CollectionPage.liked()), play: () => store.playSongs(store.likedSongs, from: 'Liked Songs')),
          for (final p in store.playlists.where((p) => p.songs.isEmpty || p.songs.any((k) => store.byKey[k]?.available ?? false)).take(3))
            _Tile(
              title: p.name,
              cover: p.songs.map((k) => store.byKey[k]).nonNulls.where((s) => s.art.isNotEmpty).firstOrNull,
              icon: Icons.queue_music_rounded,
              open: () => openPage(CollectionPage.playlist(p.id)),
              play: () => store.playSongs([for (final k in p.songs) ?store.byKey[k]], from: p.name),
            ),
          for (final a in recent.take(7)) _Tile(title: a.title, cover: a.cover, icon: Icons.album_rounded, open: () => openAlbum(a.key), play: () => store.playSongs(a.songs, from: a.title)),
        ].take(8).toList();
        final offline = store.servers.where((s) => s.problem.isNotEmpty).toList();
        return SafeArea(
          bottom: false,
          child: ListView(
            padding: const EdgeInsets.only(bottom: 32),
            children: [
              Padding(
                padding: EdgeInsets.fromLTRB(phone ? 8 : side, 16, 0, 16),
                child: Row(
                  children: [
                    if (phone) ...[
                      IconButton(tooltip: 'Servers and settings', onPressed: () => openPage(const ServersPage()), icon: const CircleAvatar(radius: 16, backgroundColor: C.accent, child: Icon(Icons.person_rounded, color: C.onAccent, size: 20))),
                      const SizedBox(width: 4),
                    ],
                    const Expanded(child: FilterRow()),
                    if (phone && store.others.isNotEmpty) IconButton(tooltip: 'Devices', onPressed: () => phoneSheet(context, const DeviceList()), icon: Icon(Icons.speaker_group_outlined, color: store.controlled != null ? C.accent : null)),
                    if (phone) IconButton(tooltip: 'Listening stats', onPressed: () => openPage(const StatsPage()), icon: const Icon(Icons.insights_rounded)),
                  ],
                ),
              ),
              for (final s in offline)
                Padding(
                  padding: EdgeInsets.fromLTRB(side, 0, side, 8),
                  child: Row(children: [const Icon(Icons.cloud_off_rounded, size: 18), const SizedBox(width: 8), Expanded(child: Text(serverProblem(s), style: const TextStyle(color: C.dim)))]),
                ),
              Padding(
                padding: EdgeInsets.symmetric(horizontal: side),
                child: LayoutBuilder(
                  builder: (_, box) {
                    final columns = box.maxWidth > 800 ? 4 : 2;
                    const gap = 8.0;
                    return Wrap(spacing: gap, runSpacing: gap, children: [for (final t in tiles) SizedBox(width: (box.maxWidth - gap * (columns - 1)) / columns - .01, height: 56, child: t)]);
                  },
                ),
              ),
              if (store.songs.isEmpty)
                Padding(
                  padding: const EdgeInsets.all(48),
                  child: Text(
                    store.filtered ? 'Nothing matches these filters.' : store.servers.any((s) => s.away) ? 'Your music comes back by itself when your server can be reached. Songs that you download stay here.' : (store.audiobooks ? 'There are no audiobooks on your servers yet.' : 'Your library is empty. Add a music folder in the web interface of your server.'),
                    textAlign: TextAlign.center,
                    style: const TextStyle(color: C.dim, fontSize: 16),
                  ),
                ),
              if (store.audiobooks) Shelf('Continue listening', [for (final a in store.startedBooks) albumCard(a)]),
              if (!store.audiobooks) ListenableBuilder(listenable: podcasts, builder: (_, _) => Column(crossAxisAlignment: CrossAxisAlignment.start, children: podcastShelves())),
              if (!store.audiobooks) Shelf('Made for you', [for (final m in store.mixes) mixCard(m)], all: () => [for (final m in store.mixes) mixCard(m)]),
              Shelf('Recently added', [for (final a in recent.take(20)) albumCard(a)], all: () => [for (final a in store.albums.toList()..sort((a, b) => b.added.compareTo(a.added))) albumCard(a)]),
              Shelf(store.audiobooks ? 'Authors' : 'Artists', [for (final a in store.artists.take(20)) artistCard(a)], all: () => [for (final a in store.artists) artistCard(a)]),
              Shelf(store.audiobooks ? 'All audiobooks' : 'Albums', [for (final a in store.albums.take(20)) albumCard(a)], all: () => [for (final a in store.albums) albumCard(a)]),
            ],
          ),
        );
      },
    ),
  );
}

class _Tile extends StatefulWidget {
  const _Tile({required this.title, required this.icon, required this.open, required this.play, this.cover});
  final String title;
  final SongView? cover;
  final IconData icon;
  final VoidCallback open;
  final VoidCallback play;
  @override
  State<_Tile> createState() => _TileState();
}

class _TileState extends State<_Tile> {
  bool _over = false;
  @override
  Widget build(BuildContext context) => Material(
    color: Colors.white.withValues(alpha: _over ? .2 : .1),
    borderRadius: BorderRadius.circular(4),
    clipBehavior: Clip.antiAlias,
    child: InkWell(
      onTap: widget.open,
      onHover: (v) => setState(() => _over = v),
      child: Row(
        children: [
          Cover(widget.cover?.picture, size: 56, radius: 0, icon: widget.icon),
          const SizedBox(width: 10),
          Expanded(child: Text(widget.title, maxLines: 2, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 14, fontWeight: FontWeight.w700))),
          if (!isPhone(context)) AnimatedOpacity(opacity: _over ? 1 : 0, duration: Motion.hover, child: PlayButton(size: 36, playing: false, onTap: widget.play)),
          const SizedBox(width: 8),
        ],
      ),
    ),
  );
}

/// Text shared by the search field of the desktop top bar and the search page.
final searchText = TextEditingController();
final searchFocus = FocusNode();

class SearchPage extends StatefulWidget {
  const SearchPage({super.key});
  @override
  State<SearchPage> createState() => _SearchPageState();
}

class _SearchPageState extends State<SearchPage> {
  List<SongView> _songs = [];
  String _shown = '';
  Timer? _wait;

  @override
  void initState() {
    super.initState();
    searchText.addListener(_changed);
    store.addListener(_search);
    _search();
  }

  @override
  void dispose() {
    _wait?.cancel();
    searchText.removeListener(_changed);
    store.removeListener(_search);
    super.dispose();
  }

  void _changed() {
    if (searchText.text.trim() == _shown) return;
    _wait?.cancel();
    _wait = Timer(const Duration(milliseconds: 120), _search);
  }

  Future<void> _search() async {
    final q = searchText.text.trim();
    final r = q.isEmpty ? <SongView>[] : await core.songs(filter: store.filter(text: q));
    if (!mounted || q != searchText.text.trim()) return;
    // Songs whose title starts with the text come first.
    final l = q.toLowerCase();
    int rank(SongView s) {
      final t = s.title.toLowerCase();
      return t.startsWith(l) ? 0 : (t.contains(l) ? 1 : 2);
    }

    r.sort((a, b) => rank(a).compareTo(rank(b)));
    setState(() {
      _songs = r;
      _shown = q;
    });
  }

  @override
  Widget build(BuildContext context) {
    final phone = isPhone(context), side = phone ? 0.0 : 24.0;
    final l = _shown.toLowerCase();
    final artists = [for (final a in store.artists) if (a.name.toLowerCase().contains(l)) a];
    final albums = [for (final a in store.albums) if (a.title.toLowerCase().contains(l) || a.artist.toLowerCase().contains(l)) a];
    final genres = <String, List<SongView>>{};
    for (final s in store.songs) {
      if (s.genre.isNotEmpty) (genres[s.genre] ??= []).add(s);
    }
    final names = genres.keys.toList()..sort((a, b) => genres[b]!.length.compareTo(genres[a]!.length));
    return Material(
      color: C.panel,
      child: SafeArea(
        bottom: false,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            if (phone)
              const Padding(padding: EdgeInsets.fromLTRB(16, 16, 16, 8), child: Text('Search', style: TextStyle(fontSize: 24, fontWeight: FontWeight.w700))),
            if (phone) const Padding(padding: EdgeInsets.symmetric(horizontal: 16), child: SearchField()),
            Padding(padding: const EdgeInsets.symmetric(vertical: 12), child: FilterRow(padding: EdgeInsets.symmetric(horizontal: phone ? 16 : 24))),
            Expanded(
              child: _shown.isEmpty
                  ? ListView(
                      children: [
                        const ShelfTitle('Browse all'),
                        Padding(
                          padding: EdgeInsets.symmetric(horizontal: phone ? 16 : 24),
                          child: GridView.builder(
                            shrinkWrap: true,
                            physics: const NeverScrollableScrollPhysics(),
                            gridDelegate: SliverGridDelegateWithMaxCrossAxisExtent(maxCrossAxisExtent: phone ? 220 : 260, mainAxisExtent: phone ? 92 : 138, crossAxisSpacing: phone ? 16 : 24, mainAxisSpacing: phone ? 16 : 24),
                            itemCount: names.length,
                            itemBuilder: (_, i) => _GenreCard(names[i], genres[names[i]]!),
                          ),
                        ),
                        const SizedBox(height: 32),
                      ],
                    )
                  : ListView(
                      padding: const EdgeInsets.only(bottom: 32),
                      children: [
                        if (_songs.isEmpty && albums.isEmpty && artists.isEmpty) Padding(padding: const EdgeInsets.all(48), child: Text('Nothing found for “$_shown”.', textAlign: TextAlign.center, style: const TextStyle(color: C.dim, fontSize: 16))),
                        if (_songs.isNotEmpty) const ShelfTitle('Songs'),
                        for (final (i, s) in _songs.take(8).indexed) Padding(padding: EdgeInsets.symmetric(horizontal: side), child: SongRow(song: s, showAlbum: true, onPlay: () => store.playSongs(_songs, index: i, from: 'Search'))),
                        Shelf('Artists', [for (final a in artists.take(20)) artistCard(a)]),
                        Shelf('Albums', [for (final a in albums.take(20)) albumCard(a)]),
                        Shelf('Your podcasts', [for (final s in podcasts.followed) if (s.title.toLowerCase().contains(l) || s.author.toLowerCase().contains(l)) showCard(s)]),
                        ListTile(
                          contentPadding: EdgeInsets.symmetric(horizontal: phone ? 16 : 24),
                          leading: const Icon(Icons.podcasts_rounded),
                          title: Text('Search podcasts for “$_shown”'),
                          trailing: const Icon(Icons.chevron_right_rounded),
                          onTap: () => openPage(PodcastsPage(search: _shown)),
                        ),
                      ],
                    ),
            ),
          ],
        ),
      ),
    );
  }
}

class _GenreCard extends StatelessWidget {
  const _GenreCard(this.name, this.songs);
  final String name;
  final List<SongView> songs;
  @override
  Widget build(BuildContext context) => CoverColor(
    picture: songs.where((s) => s.art.isNotEmpty).firstOrNull?.picture,
    builder: (_, color, _) => Pressable(
      hoverScale: 1.02,
      onTap: () => openPage(_GenrePage(name)),
      child: ClipRRect(
        borderRadius: BorderRadius.circular(8),
        child: ColoredBox(
          color: color,
          child: Stack(
            children: [
              Positioned(right: -14, bottom: -8, child: Transform.rotate(angle: .43, child: Cover(songs.where((s) => s.art.isNotEmpty).firstOrNull?.picture, size: 72))),
              Padding(padding: const EdgeInsets.all(12), child: Text(name, style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w700))),
            ],
          ),
        ),
      ),
    ),
  );
}

class _GenrePage extends StatelessWidget {
  const _GenrePage(this.name);
  final String name;
  @override
  Widget build(BuildContext context) => GridPage(name, () => [for (final a in store.albums) if (a.songs.any((s) => s.genre == name)) albumCard(a)]);
}

class SearchField extends StatelessWidget {
  const SearchField({super.key, this.onFocus});
  final VoidCallback? onFocus;
  @override
  Widget build(BuildContext context) => SizedBox(
    height: 48,
    child: ListenableBuilder(
      listenable: searchText,
      builder: (_, _) => TextField(
        controller: searchText,
        focusNode: searchFocus,
        onTap: onFocus,
        onChanged: (_) => onFocus?.call(),
        textInputAction: TextInputAction.search,
        decoration: InputDecoration(
          hintText: 'What do you want to listen to?',
          hintStyle: const TextStyle(color: C.dim),
          fillColor: C.raised,
          contentPadding: EdgeInsets.zero,
          prefixIcon: const Icon(Icons.search_rounded),
          suffixIcon: searchText.text.isEmpty ? null : IconButton(tooltip: 'Clear', onPressed: searchText.clear, icon: const Icon(Icons.close_rounded)),
          border: OutlineInputBorder(borderRadius: BorderRadius.circular(24), borderSide: BorderSide.none),
        ),
      ),
    ),
  );
}

enum LibraryKind { playlists, albums, artists, podcasts, songs }

enum LibrarySort { recent, name, creator, bpm, key }

/// Kept here because the page is made again each time its tab opens.
final _librarySort = ValueNotifier((LibrarySort.recent, false));

List<SortOption<LibrarySort>> _librarySorts(LibraryKind? kind) => [
  SortOption.date(LibrarySort.recent, switch (kind) { LibraryKind.playlists => 'Recently changed', LibraryKind.podcasts => 'Latest episode', _ => 'Recently added' }),
  const SortOption.text(LibrarySort.name, 'Alphabetical'),
  if (kind != LibraryKind.artists) SortOption.text(LibrarySort.creator, kind == LibraryKind.albums || kind == LibraryKind.songs ? 'Artist' : 'Creator'),
  if (kind == LibraryKind.songs && store.hasTempo) ...const [SortOption(LibrarySort.bpm, 'BPM', 'Slowest first', 'Fastest first'), SortOption(LibrarySort.key, 'Key', '1A to 12B', '12B to 1A')],
];

/// The library list: the left panel on desktop and a tab on phones.
class LibraryView extends StatefulWidget {
  const LibraryView({super.key, this.compact = false, this.rail = false});
  final bool compact;

  /// Shows only the covers.
  final bool rail;
  @override
  State<LibraryView> createState() => _LibraryViewState();
}

class _LibraryViewState extends State<LibraryView> {
  LibraryKind? _kind;

  @override
  Widget build(BuildContext context) => Material(
    color: C.panel,
    child: SafeArea(
      bottom: false,
      child: ListenableBuilder(
        listenable: Listenable.merge([store, podcasts, _librarySort]),
        builder: (context, _) {
          final k = _kind, sorts = _librarySorts(k);
          var (sort, backward) = _librarySort.value;
          if (!sorts.any((o) => o.value == sort)) (sort, backward) = (sorts.first.value, false);

          List<T> sorted<T>(Iterable<T> list, String Function(T) name, String Function(T) creator, int Function(T) date) {
            final keyed = [for (final x in list) (x, name(x).toLowerCase(), creator(x).toLowerCase(), date(x))];
            final way = backward ? -1 : 1;
            keyed.sort((a, b) {
              final c = switch (sort) { LibrarySort.recent => b.$4.compareTo(a.$4), LibrarySort.name => a.$2.compareTo(b.$2), LibrarySort.creator => a.$3.compareTo(b.$3), _ => 0 };
              return c != 0 ? c * way : a.$2.compareTo(b.$2);
            });
            return [for (final x in keyed) x.$1];
          }

          final byTempo = sort == LibrarySort.bpm || sort == LibrarySort.key;
          final songs = k != LibraryKind.songs
              ? const <SongView>[]
              : byTempo
              ? sortByTempo(store.songs, byKey: sort == LibrarySort.key, backward: backward)
              : sorted(store.songs, (s) => s.title, (s) => s.artist, (s) => s.added);
          final showTempo = byTempo || store.tempo.on;
          // Name, creator, date and row.
          final playlists = [
            for (final p in store.smart) (p.name, '', p.updated, () => _row(null, p.name, 'Smart playlist', () => openPage(CollectionPage.smart(p.id)), smartIcon)),
            for (final p in store.playlists)
              (p.name, p.owner, p.updated, () => _row(p.songs.map((k) => store.byKey[k]).nonNulls.where((s) => s.art.isNotEmpty).firstOrNull?.picture, p.name, 'Playlist • ${p.owner}', () => openPage(CollectionPage.playlist(p.id)), Icons.queue_music_rounded)),
          ];
          final albums = [
            for (final a in store.albums) (a.title, a.artist, a.added, () => _row(a.cover.picture, a.title, '${store.audiobooks ? 'Audiobook' : 'Album'} • ${a.artist}', () => openAlbum(a.key), Icons.album_rounded)),
          ];
          final artists = [
            for (final a in store.artists)
              (a.name, a.name, a.albums.fold(0, (m, x) => x.added > m ? x.added : m), () => _row(a.picture ?? a.albums.first.cover.picture, a.name, 'Artist', () => openPage(ArtistPage(a.key)), Icons.person_rounded, round: true)),
          ];
          final shows = [
            for (final s in podcasts.followed) (s.title, s.author, s.latest.toInt(), () => _row(s.picture, s.title, 'Podcast • ${s.author}', () => openPage(ShowPage(s.id)), Icons.podcasts_rounded)),
          ];
          // Their dates mean different things, so by date each kind stays together. By name they mix.
          final groups = switch (k) {
            LibraryKind.playlists => [playlists],
            LibraryKind.albums => [albums],
            LibraryKind.artists => [artists],
            LibraryKind.podcasts => [shows],
            LibraryKind.songs => const <Never>[],
            null => sort == LibrarySort.recent ? [playlists, albums, shows] : [[...playlists, ...albums, ...shows]],
          };
          final rows = <Widget Function()>[
            if (k == null || k == LibraryKind.playlists)
              () => _row(null, 'Liked Songs', 'Playlist • ${count(store.likedSongs.length, 'song')}', () => openPage(const CollectionPage.liked()), Icons.favorite_rounded),
            if (k == LibraryKind.podcasts || (k == null && podcasts.saved.isNotEmpty))
              () => _row(null, 'Your Episodes', count(podcasts.saved.length, 'saved episode'), () => openPage(const EpisodeListPage(EpisodeList.saved)), Icons.bookmark_rounded),
            for (final g in groups) for (final r in sorted(g, (r) => r.$1, (r) => r.$2, (r) => r.$3)) r.$4,
            if (k == LibraryKind.podcasts) () => _row(null, 'Find podcasts', 'Search or paste a feed address', () => openPage(const PodcastsPage()), Icons.add_rounded),
            if (k == LibraryKind.songs) for (final (i, s) in songs.indexed) () => widget.compact ? _row(s.picture, s.title, showTempo ? tempoAndArtist(s) : s.artist, () => store.playSongs(songs, index: i, from: 'Library'), Icons.music_note_rounded) : SongRow(song: s, showTempo: showTempo, onPlay: () => store.playSongs(songs, index: i, from: 'Library')),
          ];
          final list = Expanded(
            // A new order starts at the top.
            child: ListView.builder(key: ValueKey((k, sort, backward)), padding: EdgeInsets.symmetric(horizontal: widget.rail ? 4 : (widget.compact ? 8 : 0)), itemExtent: 64, itemCount: rows.length, itemBuilder: (_, i) => rows[i]()),
          );
          if (widget.rail) {
            return Column(
              children: [
                Padding(padding: const EdgeInsets.symmetric(vertical: 12), child: IconButton(tooltip: 'Expand Your Library', onPressed: layout.toggle, icon: const Icon(Icons.library_music_outlined))),
                list,
              ],
            );
          }
          return Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 12, 8, 4),
                child: Row(
                  children: [
                    Expanded(child: Text('Your Library', style: TextStyle(fontSize: widget.compact ? 16 : 24, fontWeight: FontWeight.w700))),
                    if (widget.compact) IconButton(tooltip: 'Collapse Your Library', onPressed: layout.toggle, icon: const Icon(Icons.keyboard_double_arrow_left_rounded, size: 20)),
                    PopupMenuButton<VoidCallback>(
                      tooltip: 'New playlist',
                      icon: const Icon(Icons.add_rounded),
                      useRootNavigator: true,
                      onSelected: (run) => run(),
                      itemBuilder: (_) => [
                        for (final (icon, name, about, run) in [
                          (Icons.queue_music_rounded, 'Playlist', 'You choose the songs', () async {
                            final n = await askName('New playlist');
                            if (n != null) await attempt(() => core.createPlaylist(name: n, keys: const []));
                          }),
                          (smartIcon, 'Smart playlist', 'Fills itself by your rules', newSmart),
                        ])
                          PopupMenuItem(
                            value: run,
                            height: 56,
                            child: Row(children: [
                              Icon(icon, size: 20),
                              const SizedBox(width: 12),
                              Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [Text(name), Text(about, style: const TextStyle(fontSize: 12, color: C.dim))]),
                            ]),
                          ),
                      ],
                    ),
                  ],
                ),
              ),
              Sideways(builder: (c) => SingleChildScrollView(
                controller: c,
                scrollDirection: Axis.horizontal,
                padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 8),
                child: Row(
                  spacing: 8,
                  children: [
                    for (final (kind, name) in const [(LibraryKind.playlists, 'Playlists'), (LibraryKind.albums, 'Albums'), (LibraryKind.artists, 'Artists'), (LibraryKind.podcasts, 'Podcasts'), (LibraryKind.songs, 'Songs')])
                      FilterPill(name, on: k == kind, onTap: () => setState(() => _kind = k == kind ? null : kind)),
                  ],
                ),
              )),
              if (!widget.compact) const FilterRow(padding: EdgeInsets.symmetric(horizontal: 16)),
              Padding(
                padding: const EdgeInsets.symmetric(horizontal: 8),
                child: Row(
                  children: [
                    Flexible(child: SortButton(options: sorts, value: sort, backward: backward, onChanged: (s, b) => _librarySort.value = (s, b))),
                    // What a filter found can become a playlist, a queue or a download.
                    if (k == LibraryKind.songs && store.filtered && songs.isNotEmpty)
                      Builder(builder: (c) => IconButton(tooltip: 'Options for these ${count(songs.length, 'song')}', onPressed: () => songMenu(c, songs), icon: const Icon(Icons.more_horiz_rounded))),
                  ],
                ),
              ),
              list,
            ],
          );
        },
      ),
    ),
  );

  Widget _row(Picture? cover, String title, String subtitle, VoidCallback open, IconData icon, {bool round = false}) => widget.rail
      ? Tooltip(
          message: '$title\n$subtitle',
          child: InkWell(borderRadius: BorderRadius.circular(6), onTap: open, child: Center(child: Cover(cover, size: 48, round: round, icon: icon))),
        )
      : InkWell(
    borderRadius: BorderRadius.circular(6),
    onTap: open,
    child: Padding(
      padding: EdgeInsets.symmetric(horizontal: widget.compact ? 8 : 16),
      child: Row(
        children: [
          Cover(cover, size: 48, round: round, icon: icon),
          const SizedBox(width: 12),
          Expanded(
            child: Column(
              mainAxisAlignment: MainAxisAlignment.center,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(title, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 16)),
                const SizedBox(height: 2),
                Text(subtitle, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 13, color: C.dim)),
              ],
            ),
          ),
        ],
      ),
    ),
  );
}
