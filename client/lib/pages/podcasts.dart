import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';
import 'package:url_launcher/url_launcher.dart';

import '../podcast_state.dart';
import '../src/rust/api/app.dart' as core;
import '../src/rust/api/podcasts.dart' as pod;
import '../src/rust/api/podcasts.dart';
import '../state.dart';
import '../theme.dart';
import '../widgets/artwork.dart';
import '../widgets/common.dart';
import '../widgets/sideways.dart';
import '../widgets/sort.dart';
import 'browse.dart';
import 'collection.dart';

/// "Today", "3 Dec" or "3 Dec 2025".
String day(int ms) {
  if (ms <= 0) return '';
  const months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
  final d = DateTime.fromMillisecondsSinceEpoch(ms), now = DateTime.now();
  final ago = DateTime.utc(now.year, now.month, now.day).difference(DateTime.utc(d.year, d.month, d.day)).inDays;
  if (ago == 0) return 'Today';
  if (ago == 1) return 'Yesterday';
  return '${d.day} ${months[d.month - 1]}${d.year == now.year ? '' : ' ${d.year}'}';
}

Widget showCard(ShowView s) => CoverCard(
  cover: s.picture,
  title: s.title,
  subtitle: s.author.isEmpty ? 'Podcast' : s.author,
  onOpen: () => openPage(ShowPage(s.id)),
  onPlay: () => attempt(() async {
    final list = await pod.episodes(show_: s.id);
    // Continue what was started, or play the newest one that was not heard.
    var i = list.indexWhere((e) => e.started);
    if (i < 0) i = list.indexWhere((e) => !e.played);
    if (list.isNotEmpty) podcasts.play(list, i < 0 ? 0 : i, from: s.title);
  }),
);

/// Shelves for the home page. Empty until something is followed.
List<Widget> podcastShelves() => [
  Shelf('Continue listening', [for (final (i, e) in podcasts.going.take(20).indexed) _EpisodeCard(e, () => podcasts.play([podcasts.going[i]], 0, from: e.song.artist))], all: () => [for (final e in podcasts.going) _EpisodeCard(e, () => podcasts.play([e], 0, from: e.song.artist))]),
  Shelf('Your podcasts', [for (final s in (podcasts.followed..sort((a, b) => b.latest.toInt().compareTo(a.latest.toInt()))).take(20)) showCard(s)], all: () => [for (final s in podcasts.followed) showCard(s)]),
];

class PodcastsPage extends StatefulWidget {
  const PodcastsPage({super.key, this.search = ''});
  final String search;
  @override
  State<PodcastsPage> createState() => _PodcastsPageState();
}

class _PodcastsPageState extends State<PodcastsPage> {
  late final _text = TextEditingController(text: widget.search);
  Timer? _wait;
  String _asked = '';
  Future<List<FoundShow>>? _found;

  @override
  void initState() {
    super.initState();
    podcasts.open();
    if (widget.search.isNotEmpty) _search();
  }

  @override
  void dispose() {
    _wait?.cancel();
    _text.dispose();
    super.dispose();
  }

  bool get _isAddress => RegExp(r'^\w+://|^[\w-]+(\.[\w-]+)+/\S').hasMatch(_text.text.trim());

  void _typed(String _) {
    _wait?.cancel();
    setState(() {});
    // The directory allows few requests a minute, so wait for a pause.
    _wait = Timer(const Duration(milliseconds: 500), _search);
  }

  void _search() {
    _wait?.cancel();
    final q = _text.text.trim();
    if (!mounted || q == _asked) return;
    setState(() {
      _asked = q;
      _found = q.length < 2 || _isAddress ? null : podcasts.search(q);
    });
  }

  void _pick(String topic) {
    _text.text = topic;
    _search();
  }

  @override
  Widget build(BuildContext context) {
    final phone = isPhone(context), side = phone ? 16.0 : 24.0;
    return Material(
      color: C.panel,
      child: SafeArea(
        bottom: false,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Padding(padding: EdgeInsets.fromLTRB(8, 8, 8, 0), child: Row(children: [BackButton(), Text('Podcasts', style: TextStyle(fontSize: 24, fontWeight: FontWeight.w700))])),
            Padding(
              padding: EdgeInsets.fromLTRB(side, 8, side, 8),
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 474),
                child: TextField(
                  controller: _text,
                  onChanged: _typed,
                  onSubmitted: (_) => _isAddress ? _openAddress(_text.text) : _search(),
                  textInputAction: TextInputAction.search,
                  decoration: InputDecoration(
                    hintText: 'Find a podcast, or paste its feed address',
                    hintStyle: const TextStyle(color: C.dim),
                    fillColor: C.raised,
                    contentPadding: EdgeInsets.zero,
                    prefixIcon: const Icon(Icons.search_rounded),
                    suffixIcon: _text.text.isEmpty ? null : IconButton(tooltip: 'Clear', onPressed: () => _pick(''), icon: const Icon(Icons.close_rounded)),
                    border: OutlineInputBorder(borderRadius: BorderRadius.circular(24), borderSide: BorderSide.none),
                  ),
                ),
              ),
            ),
            Expanded(
              child: _isAddress
                  ? ListView(
                      children: [
                        ListTile(
                          contentPadding: EdgeInsets.symmetric(horizontal: side),
                          leading: const Icon(Icons.rss_feed_rounded),
                          title: const Text('Open this address'),
                          subtitle: Text(_text.text.trim(), maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(color: C.dim)),
                          onTap: () => _openAddress(_text.text),
                        ),
                      ],
                    )
                  : _found == null
                  ? _start(phone, side)
                  : _results(side),
            ),
          ],
        ),
      ),
    );
  }

  Widget _results(double side) => FutureBuilder(
    future: _found,
    builder: (_, r) {
      if (r.connectionState != ConnectionState.done) return const Center(child: CircularProgressIndicator());
      final list = r.data;
      if (list == null || list.isEmpty) {
        return Padding(
          padding: const EdgeInsets.all(48),
          child: Center(child: Text(r.hasError ? errorText(r.error!) : 'Nothing found for “$_asked”.', textAlign: TextAlign.center, style: const TextStyle(color: C.dim, fontSize: 16))),
        );
      }
      return ListView.builder(
        itemCount: list.length + 1,
        itemBuilder: (_, i) => i == list.length
            ? Padding(padding: EdgeInsets.all(side), child: const Text('Results from the Apple Podcasts directory', style: TextStyle(color: C.faint, fontSize: 12)))
            : _FoundRow(list[i], side),
      );
    },
  );

  Widget _start(bool phone, double side) => ListenableBuilder(
    listenable: podcasts,
    builder: (_, _) => ListView(
      padding: const EdgeInsets.only(bottom: 32),
      children: [
        ...podcastShelves(),
        if (podcasts.saved.isNotEmpty || podcasts.downloaded.isNotEmpty)
          Padding(
            padding: EdgeInsets.fromLTRB(side, 24, side, 0),
            child: Wrap(
              spacing: 8,
              runSpacing: 8,
              children: [
                if (podcasts.saved.isNotEmpty) ActionChip(avatar: const Icon(Icons.bookmark_rounded, size: 18, color: C.accent), label: Text('Your Episodes (${podcasts.saved.length})'), onPressed: () => openPage(const EpisodeListPage(EpisodeList.saved))),
                if (podcasts.downloaded.isNotEmpty) ActionChip(avatar: const Icon(Icons.arrow_circle_down_rounded, size: 18, color: C.accent), label: Text('Downloaded (${podcasts.downloaded.length})'), onPressed: () => openPage(const EpisodeListPage(EpisodeList.downloaded))),
              ],
            ),
          ),
        if (podcasts.fresh.isNotEmpty) ShelfTitle('New episodes', onAll: () => openPage(const EpisodeListPage(EpisodeList.new_))),
        for (final (i, e) in podcasts.fresh.take(5).indexed) EpisodeRow(e, onPlay: () => podcasts.play(podcasts.fresh, i, from: 'New episodes')),
        const ShelfTitle('Browse topics'),
        Padding(
          padding: EdgeInsets.symmetric(horizontal: side),
          child: GridView.builder(
            shrinkWrap: true,
            physics: const NeverScrollableScrollPhysics(),
            gridDelegate: SliverGridDelegateWithMaxCrossAxisExtent(maxCrossAxisExtent: phone ? 220 : 260, mainAxisExtent: 92, crossAxisSpacing: 16, mainAxisSpacing: 16),
            itemCount: _topics.length,
            itemBuilder: (_, i) {
              final (name, icon) = _topics[i];
              return Pressable(
                hoverScale: 1.02,
                onTap: () => _pick(name),
                child: ClipRRect(
                  borderRadius: BorderRadius.circular(8),
                  child: ColoredBox(
                    color: HSLColor.fromAHSL(1, i * 360 / _topics.length, .45, .32).toColor(),
                    child: Stack(
                      children: [
                        Positioned(right: -8, bottom: -10, child: Transform.rotate(angle: .3, child: Icon(icon, size: 72, color: Colors.white.withValues(alpha: .35)))),
                        Padding(padding: const EdgeInsets.all(12), child: Text(name, style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w700))),
                      ],
                    ),
                  ),
                ),
              );
            },
          ),
        ),
      ],
    ),
  );

  static const _topics = [
    ('News', Icons.newspaper_rounded), ('Comedy', Icons.theater_comedy_rounded), ('True crime', Icons.fingerprint_rounded), ('Technology', Icons.memory_rounded),
    ('Science', Icons.science_rounded), ('History', Icons.account_balance_rounded), ('Business', Icons.trending_up_rounded), ('Sports', Icons.sports_soccer_rounded),
    ('Music', Icons.music_note_rounded), ('Health', Icons.favorite_rounded), ('Film and TV', Icons.movie_rounded), ('Kids', Icons.toys_rounded),
  ];
}

Future<void> _openAddress(String url) async {
  String? id;
  if (await attempt(() async => id = await pod.openShow(url: url.trim()))) openPage(ShowPage(id!));
}

class _FoundRow extends StatefulWidget {
  const _FoundRow(this.show, this.side);
  final FoundShow show;
  final double side;
  @override
  State<_FoundRow> createState() => _FoundRowState();
}

class _FoundRowState extends State<_FoundRow> {
  bool _busy = false;
  @override
  Widget build(BuildContext context) {
    final s = widget.show;
    const empty = ColoredBox(color: C.artwork, child: Icon(Icons.podcasts_rounded, color: C.faint));
    return InkWell(
      onTap: _busy
          ? null
          : () async {
              setState(() => _busy = true);
              await _openAddress(s.url);
              if (mounted) setState(() => _busy = false);
            },
      child: Padding(
        padding: EdgeInsets.symmetric(horizontal: widget.side, vertical: 8),
        child: Row(
          children: [
            ClipRRect(
              borderRadius: BorderRadius.circular(4),
              child: SizedBox.square(dimension: 56, child: s.image.isEmpty ? empty : Image.network(s.image, cacheWidth: 168, fit: BoxFit.cover, excludeFromSemantics: true, errorBuilder: (_, _, _) => empty)),
            ),
            const SizedBox(width: 12),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Text(s.title, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 16)),
                  const SizedBox(height: 2),
                  Text([s.author, s.category].where((x) => x.isNotEmpty).join(' • '), maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(color: C.dim, fontSize: 13)),
                ],
              ),
            ),
            if (_busy) const SizedBox.square(dimension: 20, child: CircularProgressIndicator(strokeWidth: 2)) else const Icon(Icons.chevron_right_rounded),
          ],
        ),
      ),
    );
  }
}

class _EpisodeCard extends StatelessWidget {
  const _EpisodeCard(this.episode, this.onPlay);
  final EpisodeView episode;
  final VoidCallback onPlay;
  @override
  Widget build(BuildContext context) => CoverCard(
    cover: episode.song.picture,
    title: episode.song.title,
    subtitle: _left(episode, null),
    onOpen: () => openPage(EpisodePage(episode)),
    onPlay: onPlay,
  );
}

/// "42 min", "12 min left" or "Played".
String _left(EpisodeView e, int? now) {
  final at = now ?? e.positionMs, total = e.song.durationMs;
  if (now == null && e.played) return 'Played';
  if (total <= 0) return at > 0 ? 'Started' : '';
  return at > 0 ? '${longTime((total - at).clamp(60000, total + 60000))} left' : longTime(total);
}

/// One episode in a list: what it is about, how far you are, and what you can do with it.
class EpisodeRow extends StatelessWidget {
  const EpisodeRow(this.episode, {super.key, required this.onPlay, this.showCover = true});
  final EpisodeView episode;
  final VoidCallback onPlay;
  final bool showCover;

  @override
  Widget build(BuildContext context) {
    final phone = isPhone(context), e = episode, s = e.song;
    return InkWell(
      onTap: () => openPage(EpisodePage(e)),
      onLongPress: phone ? () => episodeMenu(context, e) : null,
      onSecondaryTapUp: (d) => episodeMenu(context, e, at: d.globalPosition),
      child: Padding(
        padding: EdgeInsets.fromLTRB(phone ? 16 : 24, 16, phone ? 8 : 24, 4),
        child: ValueListenableBuilder(
          valueListenable: store.player,
          builder: (context, p, _) {
            final current = p?.song?.key == e.id, playing = current && p!.playing;
            final at = current ? p!.positionMs : e.positionMs;
            final done = s.durationMs <= 0 ? 0.0 : (at / s.durationMs).clamp(0.0, 1.0);
            return Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    if (showCover) ...[Cover(s.picture, size: phone ? 48 : 56, icon: Icons.podcasts_rounded), const SizedBox(width: 12)],
                    Expanded(
                      child: Column(
                        crossAxisAlignment: CrossAxisAlignment.start,
                        children: [
                          Text(s.title, maxLines: 2, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: 16, fontWeight: FontWeight.w600, color: current ? C.accent : (e.played ? C.dim : C.text))),
                          if (showCover) Padding(padding: const EdgeInsets.only(top: 2), child: Text(s.artist, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(color: C.dim, fontSize: 13))),
                        ],
                      ),
                    ),
                  ],
                ),
                if (e.summary.isNotEmpty) ...[
                  const SizedBox(height: 8),
                  Text(e.summary, maxLines: 2, overflow: TextOverflow.ellipsis, style: const TextStyle(color: C.dim, fontSize: 14, height: 1.35)),
                ],
                const SizedBox(height: 10),
                Row(
                  children: [
                    if (e.played && !current) const Padding(padding: EdgeInsets.only(right: 6), child: Icon(Icons.check_circle_rounded, size: 16, color: C.accent)),
                    if (e.kind != 'full' || e.explicit)
                      Container(
                        margin: const EdgeInsets.only(right: 6),
                        padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 1),
                        decoration: BoxDecoration(color: C.raisedHover, borderRadius: BorderRadius.circular(2)),
                        child: Text([if (e.kind != 'full') e.kind.toUpperCase(), if (e.explicit) 'EXPLICIT'].join(' • '), style: const TextStyle(fontSize: 9, fontWeight: FontWeight.w700, color: C.dim)),
                      ),
                    Flexible(child: Text([day(e.published.toInt()), _left(e, current ? at : null)].where((x) => x.isNotEmpty).join(' • '), maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(color: C.dim, fontSize: 13))),
                    if (at > 0 && done > 0 && (current || !e.played)) ...[
                      const SizedBox(width: 12),
                      SizedBox(width: phone ? 64 : 96, child: ClipRRect(borderRadius: BorderRadius.circular(2), child: LinearProgressIndicator(value: done, minHeight: 4, backgroundColor: Colors.white.withValues(alpha: .3), color: C.accent))),
                    ],
                  ],
                ),
                Row(
                  children: [
                    Transform.translate(offset: const Offset(-10, 0), child: Row(children: _episodeActions(context, e))),
                    const Spacer(),
                    PlayButton(size: 32, playing: playing, color: C.text, iconColor: Colors.black, onTap: () => current ? core.setPlaying(on_: !playing) : onPlay()),
                  ],
                ),
                if (!phone) const Divider(height: 9, color: C.raisedHover),
              ],
            );
          },
        ),
      ),
    );
  }
}

List<Widget> _episodeActions(BuildContext context, EpisodeView e) {
  final busy = store.downloading.contains(e.id);
  return [
    IconButton(
      tooltip: e.saved ? 'Remove from Your Episodes' : 'Save to Your Episodes',
      onPressed: () => _save(e),
      icon: AnimatedSwitcher(
        duration: Motion.waveIn,
        transitionBuilder: (c, a) => ScaleTransition(scale: CurvedAnimation(parent: a, curve: Curves.easeOutBack), child: c),
        child: Icon(e.saved ? Icons.check_circle : Icons.add_circle_outline, key: ValueKey(e.saved), color: e.saved ? C.accent : C.dim),
      ),
    ),
    IconButton(
      tooltip: e.song.downloaded ? 'Remove download' : (busy ? 'Stop downloading' : 'Download'),
      onPressed: () => e.song.downloaded || busy ? removeDownloads([e.id]) : download([e.id]),
      icon: busy ? const SizedBox.square(dimension: 20, child: CircularProgressIndicator(strokeWidth: 2)) : Icon(e.song.downloaded ? Icons.arrow_circle_down_rounded : Icons.arrow_circle_down_outlined, color: e.song.downloaded ? C.accent : C.dim),
    ),
    Builder(builder: (c) => IconButton(tooltip: 'More options for ${e.song.title}', onPressed: () => episodeMenu(c, e), icon: Icon(isPhone(context) ? Icons.more_vert_rounded : Icons.more_horiz_rounded))),
  ];
}

Future<void> _save(EpisodeView e) => attempt(() => pod.saveEpisode(id: e.id, on_: !e.saved), done: e.saved ? 'Removed from Your Episodes' : 'Saved to Your Episodes');

void episodeMenu(BuildContext context, EpisodeView e, {Offset? at}) => songMenu(
  context,
  [e.song],
  at: at,
  extra: [
    if (e.played || e.positionMs > 0) (Icons.replay_rounded, 'Mark as unplayed', () => attempt(() => pod.setPlayed(ids: [e.id], played: false))),
    if (!e.played) (Icons.check_rounded, 'Mark as played', () => attempt(() => pod.setPlayed(ids: [e.id], played: true))),
  ],
);

/// New, saved, started or downloaded episodes of all shows.
class EpisodeListPage extends StatelessWidget {
  const EpisodeListPage(this.list, {super.key});
  final EpisodeList list;
  @override
  Widget build(BuildContext context) {
    podcasts.open();
    final (title, empty) = switch (list) {
      EpisodeList.new_ => ('New episodes', 'Episodes of podcasts you follow will appear here.'),
      EpisodeList.continue_ => ('Continue listening', 'Episodes you started will appear here.'),
      EpisodeList.saved => ('Your Episodes', 'Episodes you save will appear here.'),
      EpisodeList.downloaded => ('Downloaded episodes', 'Episodes you download will appear here.'),
    };
    return Material(
      color: C.panel,
      child: SafeArea(
        bottom: false,
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Padding(padding: const EdgeInsets.all(8), child: Row(children: [const BackButton(), Text(title, style: const TextStyle(fontSize: 24, fontWeight: FontWeight.w700))])),
            Expanded(
              child: ListenableBuilder(
                listenable: podcasts,
                builder: (_, _) {
                  final l = switch (list) {
                    EpisodeList.new_ => podcasts.fresh,
                    EpisodeList.continue_ => podcasts.going,
                    EpisodeList.saved => podcasts.saved,
                    EpisodeList.downloaded => podcasts.downloaded,
                  };
                  if (l.isEmpty) return Center(child: Text(empty, style: const TextStyle(color: C.dim)));
                  return ListView.builder(
                    padding: const EdgeInsets.only(bottom: 32),
                    itemCount: l.length,
                    itemBuilder: (_, i) => EpisodeRow(l[i], key: ValueKey(l[i].id), onPlay: () => podcasts.play(l, i, from: title)),
                  );
                },
              ),
            ),
          ],
        ),
      ),
    );
  }
}

enum _Only { all, unplayed, started, downloaded }

class ShowPage extends StatefulWidget {
  const ShowPage(this.show, {super.key});
  final String show;
  @override
  State<ShowPage> createState() => _ShowPageState();
}

class _ShowPageState extends State<ShowPage> {
  final _scroll = ScrollController();
  final _stuck = ValueNotifier(false);
  final _text = TextEditingController();
  List<EpisodeView>? _all;
  int _version = -1;
  _Only _only = _Only.all;
  bool _oldest = false;
  bool _searching = false;
  bool _wide = false;
  bool _busy = false;

  @override
  void initState() {
    super.initState();
    _scroll.addListener(() => _stuck.value = _scroll.offset > (isPhone(context) ? 120 : 190));
    podcasts.open();
    podcasts.addListener(_load);
    _load();
  }

  @override
  void dispose() {
    podcasts.removeListener(_load);
    _scroll.dispose();
    _stuck.dispose();
    _text.dispose();
    super.dispose();
  }

  Future<void> _load() async {
    final v = podcasts.version;
    final list = await pod.episodes(show_: widget.show);
    if (!mounted || v < _version) return;
    setState(() {
      _all = list;
      _version = v;
    });
  }

  List<EpisodeView> get _shown {
    final q = _text.text.trim().toLowerCase();
    final l = [
      for (final e in _all ?? const <EpisodeView>[])
        if (switch (_only) { _Only.all => true, _Only.unplayed => !e.played, _Only.started => e.started, _Only.downloaded => e.song.downloaded })
          if (q.isEmpty || e.song.title.toLowerCase().contains(q) || e.summary.toLowerCase().contains(q)) e,
    ];
    return _oldest ? l.reversed.toList() : l;
  }

  Future<void> _follow(ShowView s) async {
    setState(() => _busy = true);
    await attempt(() => pod.followShow(id: s.id, on_: !s.followed), done: s.followed ? 'You no longer follow ${s.title}' : 'You follow ${s.title}');
    if (mounted) setState(() => _busy = false);
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: podcasts,
    builder: (context, _) {
      final s = podcasts.show(widget.show);
      if (s == null) {
        return Material(
          color: C.panel,
          child: SafeArea(child: Stack(children: [const Padding(padding: EdgeInsets.all(8), child: BackButton()), Center(child: podcasts.version == 0 ? const CircularProgressIndicator() : const Text('This podcast is no longer in your library.', style: TextStyle(color: C.dim)))])),
        );
      }
      final phone = isPhone(context), list = _shown;
      return CoverColor(
        picture: s.picture,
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
                      child: SafeArea(bottom: false, child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [_header(s, phone), _actions(s, phone), _about(s, phone), _filters(phone)])),
                    ),
                  ),
                  if (_all == null)
                    const SliverToBoxAdapter(child: Padding(padding: EdgeInsets.all(48), child: Center(child: CircularProgressIndicator())))
                  else if (list.isEmpty)
                    SliverToBoxAdapter(child: Padding(padding: const EdgeInsets.all(48), child: Text(_all!.isEmpty ? 'This podcast has no episodes yet.' : 'No episodes match.', textAlign: TextAlign.center, style: const TextStyle(color: C.dim)))),
                  SliverPadding(
                    padding: const EdgeInsets.only(bottom: 32),
                    sliver: SliverList.builder(
                      itemCount: list.length,
                      itemBuilder: (_, i) => EpisodeRow(list[i], key: ValueKey(list[i].id), showCover: false, onPlay: () => podcasts.play(list, i, from: s.title)),
                    ),
                  ),
                ],
              ),
              TopBar(color: color, stuck: _stuck, title: s.title),
            ],
          ),
        ),
      );
    },
  );

  Widget _header(ShowView s, bool phone) {
    final art = DecoratedBox(
      decoration: const BoxDecoration(boxShadow: [BoxShadow(color: Color(0x80000000), offset: Offset(0, 4), blurRadius: 60)]),
      child: Cover(s.picture, size: phone ? 124 : 188, radius: 8, icon: Icons.podcasts_rounded),
    );
    return Padding(
      padding: phone ? const EdgeInsets.fromLTRB(16, 56, 16, 0) : const EdgeInsets.fromLTRB(24, 64, 24, 24),
      child: Row(
        crossAxisAlignment: phone ? CrossAxisAlignment.start : CrossAxisAlignment.end,
        children: [
          art,
          SizedBox(width: phone ? 16 : 24),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                if (!phone) const Text('Podcast', style: TextStyle(fontSize: 14)),
                if (phone)
                  Text(s.title, maxLines: 3, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 22, fontWeight: FontWeight.w800, height: 1.15))
                else
                  SizedBox(height: 92, child: FittedBox(fit: BoxFit.scaleDown, alignment: Alignment.centerLeft, child: Text(s.title, style: const TextStyle(fontSize: 72, fontWeight: FontWeight.w800, letterSpacing: -2)))),
                const SizedBox(height: 6),
                Text(s.author, maxLines: 2, overflow: TextOverflow.ellipsis, style: TextStyle(fontSize: phone ? 14 : 20, fontWeight: FontWeight.w600)),
              ],
            ),
          ),
        ],
      ),
    );
  }

  Widget _actions(ShowView s, bool phone) => Padding(
    padding: EdgeInsets.fromLTRB(phone ? 16 : 24, 16, 8, 8),
    child: Row(
      children: [
        Pressable(
          onTap: _busy ? null : () => _follow(s),
          child: AnimatedContainer(
            duration: Motion.hover,
            height: 32,
            padding: const EdgeInsets.symmetric(horizontal: 16),
            alignment: Alignment.center,
            decoration: BoxDecoration(border: Border.all(color: s.followed ? C.accent : C.faint), borderRadius: BorderRadius.circular(16)),
            child: Text(s.followed ? 'Following' : 'Follow', style: const TextStyle(fontWeight: FontWeight.w700, fontSize: 14)),
          ),
        ),
        const SizedBox(width: 8),
        if (s.followed)
          IconButton(
            tooltip: s.autoDownload ? 'Stop downloading new episodes' : 'Download new episodes on this device',
            onPressed: () {
              pod.setAutoDownload(show_: s.id, on_: !s.autoDownload);
              say(s.autoDownload ? 'New episodes are no longer downloaded' : 'New episodes will be downloaded, and removed once played');
            },
            icon: Icon(s.autoDownload ? Icons.download_for_offline_rounded : Icons.download_for_offline_outlined, color: s.autoDownload ? C.accent : C.dim),
          ),
        PopupMenuButton<VoidCallback>(
          tooltip: 'More options for ${s.title}',
          icon: const Icon(Icons.more_horiz_rounded),
          onSelected: (run) => run(),
          itemBuilder: (_) => [
            PopupMenuItem(value: () => attempt(() => pod.refreshShow(id: s.id), done: 'Up to date'), child: const Text('Check for new episodes')),
            PopupMenuItem(value: () => attempt(() => pod.setPlayed(ids: [for (final e in _all ?? const <EpisodeView>[]) if (!e.played) e.id], played: true)), child: const Text('Mark all as played')),
            if (s.link.startsWith('http')) PopupMenuItem(value: () => _visit(s.link), child: const Text('Open website')),
            PopupMenuItem(value: () { Clipboard.setData(ClipboardData(text: s.url)); say('Address copied'); }, child: const Text('Copy feed address')),
          ],
        ),
      ],
    ),
  );

  Widget _about(ShowView s, bool phone) => Padding(
    padding: EdgeInsets.symmetric(horizontal: phone ? 16 : 24),
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        if (s.error.isNotEmpty)
          Padding(padding: const EdgeInsets.only(bottom: 8), child: Text('${s.error} Episodes may be out of date.', style: const TextStyle(color: C.error, fontSize: 13))),
        if (s.description.isNotEmpty)
          InkWell(
            onTap: () => setState(() => _wide = !_wide),
            child: AnimatedSize(
              duration: Motion.pageIn,
              curve: Motion.standard,
              alignment: Alignment.topCenter,
              child: ConstrainedBox(
                constraints: const BoxConstraints(maxWidth: 720),
                child: Text(s.description, maxLines: _wide ? null : 3, overflow: _wide ? null : TextOverflow.ellipsis, style: const TextStyle(color: C.dim, fontSize: 14, height: 1.4)),
              ),
            ),
          ),
        if (s.categories.isNotEmpty) Padding(padding: const EdgeInsets.only(top: 8), child: Text(s.categories.take(3).join(' • '), style: const TextStyle(color: C.faint, fontSize: 13))),
      ],
    ),
  );

  Widget _filters(bool phone) => Padding(
    padding: const EdgeInsets.only(top: 16),
    child: Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            Expanded(
              child: Sideways(builder: (c) => SingleChildScrollView(
                controller: c,
                scrollDirection: Axis.horizontal,
                padding: EdgeInsets.only(left: phone ? 16 : 24, right: 8),
                child: Row(
                  spacing: 8,
                  children: [
                    for (final (o, name) in const [(_Only.all, 'All episodes'), (_Only.unplayed, 'Unplayed'), (_Only.started, 'In progress'), (_Only.downloaded, 'Downloaded')])
                      FilterPill(name, on: _only == o, onTap: () => setState(() => _only = o)),
                  ],
                ),
              )),
            ),
            IconButton(
              tooltip: 'Search in this podcast',
              onPressed: () => setState(() {
                _searching = !_searching;
                if (!_searching) _text.clear();
              }),
              icon: Icon(_searching ? Icons.search_off_rounded : Icons.search_rounded, size: 20),
            ),
            const SizedBox(width: 8),
          ],
        ),
        if (_searching)
          Padding(
            padding: EdgeInsets.fromLTRB(phone ? 16 : 24, 8, phone ? 16 : 24, 0),
            child: TextField(controller: _text, autofocus: true, textAlignVertical: TextAlignVertical.center, onChanged: (_) => setState(() {}), decoration: const InputDecoration(hintText: 'Find an episode', isDense: true, prefixIcon: Icon(Icons.search_rounded))),
          ),
        Padding(
          padding: EdgeInsets.symmetric(horizontal: phone ? 8 : 16),
          child: SortButton(title: 'Sort episodes', options: const [SortOption.date(null, 'Date')], value: null, backward: _oldest, onChanged: (_, b) => setState(() => _oldest = b)),
        ),
      ],
    ),
  );
}

Future<void> _visit(String url) => attempt(() async {
  if (!await launchUrl(Uri.parse(url), mode: LaunchMode.externalApplication)) throw 'This link could not be opened.';
});

class EpisodePage extends StatefulWidget {
  const EpisodePage(this.episode, {super.key});
  final EpisodeView episode;
  @override
  State<EpisodePage> createState() => _EpisodePageState();
}

class _EpisodePageState extends State<EpisodePage> {
  final _scroll = ScrollController();
  final _stuck = ValueNotifier(false);
  late EpisodeView _e = widget.episode;
  String? _notes;

  @override
  void initState() {
    super.initState();
    _scroll.addListener(() => _stuck.value = _scroll.offset > 140);
    podcasts.open();
    podcasts.addListener(_reload);
    pod.episodeNotes(id: _e.id).then((t) => t, onError: (_) => _e.summary).then((t) {
      if (mounted) setState(() => _notes = t);
    });
  }

  @override
  void dispose() {
    podcasts.removeListener(_reload);
    _scroll.dispose();
    _stuck.dispose();
    super.dispose();
  }

  Future<void> _reload() async {
    final e = (await pod.episodes(show_: _e.show_)).where((e) => e.id == _e.id).firstOrNull;
    if (mounted && e != null) setState(() => _e = e);
  }

  void _jump(int ms) {
    if (store.player.value?.song?.key == _e.id) {
      core.seek(ms: ms);
      core.setPlaying(on_: true);
    } else {
      store.playingFrom = _e.song.artist;
      core.play(keys: [_e.id], index: 0, atMs: ms);
    }
  }

  @override
  Widget build(BuildContext context) {
    final phone = isPhone(context), s = _e.song, side = phone ? 16.0 : 24.0;
    return CoverColor(
      picture: s.picture,
      builder: (context, color, _) => Material(
        color: C.panel,
        child: Stack(
          children: [
            SingleChildScrollView(
              controller: _scroll,
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Container(
                    width: double.infinity,
                    decoration: BoxDecoration(gradient: LinearGradient(begin: Alignment.topCenter, end: Alignment.bottomCenter, colors: [color, C.panel])),
                    padding: EdgeInsets.fromLTRB(side, 64, side, 8),
                    child: SafeArea(
                      bottom: false,
                      child: ValueListenableBuilder(
                        valueListenable: store.player,
                        builder: (context, p, _) {
                          final current = p?.song?.key == _e.id, playing = current && p!.playing;
                          final at = current ? p!.positionMs : _e.positionMs;
                          return Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              InkWell(
                                onTap: () => openPage(ShowPage(_e.show_)),
                                child: Row(
                                  mainAxisSize: MainAxisSize.min,
                                  children: [
                                    Cover(s.picture, size: phone ? 48 : 64, icon: Icons.podcasts_rounded),
                                    const SizedBox(width: 12),
                                    Flexible(child: Text(s.artist, maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w700))),
                                  ],
                                ),
                              ),
                              const SizedBox(height: 16),
                              Text(s.title, style: TextStyle(fontSize: phone ? 24 : 40, fontWeight: FontWeight.w800, height: 1.15)),
                              const SizedBox(height: 10),
                              Text(
                                [
                                  day(_e.published.toInt()),
                                  if (_e.season > 0 && _e.number > 0) 'Season ${_e.season}, episode ${_e.number}' else if (_e.number > 0) 'Episode ${_e.number}',
                                  _left(_e, current ? at : null),
                                ].where((x) => x.isNotEmpty).join(' • '),
                                style: const TextStyle(color: C.dim, fontSize: 14),
                              ),
                              if (at > 0 && s.durationMs > 0) ...[
                                const SizedBox(height: 12),
                                SizedBox(width: phone ? double.infinity : 320, child: ClipRRect(borderRadius: BorderRadius.circular(2), child: LinearProgressIndicator(value: (at / s.durationMs).clamp(0.0, 1.0), minHeight: 4, backgroundColor: Colors.white.withValues(alpha: .3), color: C.accent))),
                              ],
                              const SizedBox(height: 12),
                              Row(
                                children: [
                                  PlayButton(playing: playing, onTap: () => current ? core.setPlaying(on_: !playing) : podcasts.play([_e], 0, from: s.artist)),
                                  const SizedBox(width: 12),
                                  ..._episodeActions(context, _e),
                                ],
                              ),
                            ],
                          );
                        },
                      ),
                    ),
                  ),
                  Padding(
                    padding: EdgeInsets.fromLTRB(side, 16, side, 48),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        const Text('Episode description', style: TextStyle(fontSize: 20, fontWeight: FontWeight.w700)),
                        const SizedBox(height: 12),
                        if (_notes == null) const Center(child: CircularProgressIndicator()) else ConstrainedBox(constraints: const BoxConstraints(maxWidth: 720), child: Notes(_notes!, onTime: _jump, lengthMs: s.durationMs)),
                        const SizedBox(height: 24),
                        TextButton(onPressed: () => openPage(ShowPage(_e.show_)), child: const Text('See all episodes', style: TextStyle(fontWeight: FontWeight.w700))),
                      ],
                    ),
                  ),
                ],
              ),
            ),
            TopBar(color: color, stuck: _stuck, title: s.title),
          ],
        ),
      ),
    );
  }
}

/// Links and times in the notes of an episode: (start, end, link or null, milliseconds or null).
List<(int, int, String?, int?)> noteLinks(String text, int lengthMs) {
  final out = <(int, int, String?, int?)>[];
  for (final m in RegExp(r'(https?://[^\s<>"“”]+)|(?<![\d:.])((?:\d{1,2}:)?\d{1,2}:[0-5]\d)(?![\d:])').allMatches(text)) {
    if (m[1] != null) {
      var link = m[1]!;
      // Punctuation after a link belongs to the sentence, and so does a bracket that was opened before it.
      while (RegExp(r'[.,;:!?\x27)\]]$').hasMatch(link) && !(link.endsWith(')') && link.contains('('))) {
        link = link.substring(0, link.length - 1);
      }
      out.add((m.start, m.start + link.length, link, null));
    } else {
      final ms = m[2]!.split(':').fold(0, (t, p) => t * 60 + int.parse(p)) * 1000;
      // A time beyond the end is a time of day or a score.
      if (lengthMs <= 0 || ms < lengthMs) out.add((m.start, m.end, null, ms));
    }
  }
  return out;
}

class Notes extends StatefulWidget {
  const Notes(this.text, {super.key, required this.onTime, required this.lengthMs});
  final String text;
  final void Function(int ms) onTime;
  final int lengthMs;
  @override
  State<Notes> createState() => _NotesState();
}

class _NotesState extends State<Notes> {
  final _taps = <TapGestureRecognizer>[];
  List<InlineSpan> _spans = [];

  @override
  void initState() {
    super.initState();
    _build();
  }

  @override
  void didUpdateWidget(Notes old) {
    super.didUpdateWidget(old);
    if (old.text != widget.text || old.lengthMs != widget.lengthMs) _build();
  }

  void _clear() {
    for (final t in _taps) {
      t.dispose();
    }
    _taps.clear();
  }

  @override
  void dispose() {
    _clear();
    super.dispose();
  }

  void _build() {
    _clear();
    final t = widget.text;
    var at = 0;
    _spans = [];
    for (final (from, to, link, ms) in noteLinks(t, widget.lengthMs)) {
      final tap = TapGestureRecognizer()..onTap = () => link != null ? _visit(link) : widget.onTime(ms!);
      _taps.add(tap);
      _spans
        ..add(TextSpan(text: t.substring(at, from)))
        ..add(TextSpan(text: t.substring(from, to), recognizer: tap, mouseCursor: SystemMouseCursors.click, style: TextStyle(color: link != null ? C.text : C.accent, fontWeight: FontWeight.w600, decoration: link != null ? TextDecoration.underline : null)));
      at = to;
    }
    _spans.add(TextSpan(text: t.substring(at)));
  }

  @override
  Widget build(BuildContext context) => widget.text.isEmpty
      ? const Text('This episode has no description.', style: TextStyle(color: C.dim))
      : Text.rich(TextSpan(children: _spans), style: const TextStyle(color: C.dim, fontSize: 15, height: 1.5));
}
