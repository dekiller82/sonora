import 'dart:convert';

import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../podcast_state.dart';
import '../state.dart';
import '../theme.dart';
import '../widgets/common.dart';
import '../widgets/sideways.dart';

typedef _Top = ({String key, int plays, int ms});

/// Listening totals of all servers together.
class StatsPage extends StatefulWidget {
  const StatsPage({super.key});
  @override
  State<StatsPage> createState() => _StatsPageState();
}

class _StatsPageState extends State<StatsPage> {
  int _days = 28;
  late Future<Map<String, List<_Top>>> _data = _load();
  int _ms = 0, _plays = 0;
  List<({String track, int at})> _history = [];

  Future<Map<String, List<_Top>>> _load() async {
    final now = DateTime.now();
    final from = _days == 0 ? 0 : now.subtract(Duration(days: _days)).millisecondsSinceEpoch;
    final lists = <String, Map<String, _Top>>{};
    var ms = 0, plays = 0;
    final history = <({String track, int at})>[];
    for (final text in await core.stats(from: from, offsetMinutes: now.timeZoneOffset.inMinutes)) {
      final v = jsonDecode(text) as Map<String, dynamic>;
      ms += v['total']['ms'] as int;
      plays += v['total']['plays'] as int;
      for (final h in v['history'] as List) {
        final k = core.songKey(trackId: h['track'] as String);
        if (k != null) history.add((track: k, at: h['at'] as int));
      }
      for (final name in ['topTracks', 'topArtists', 'topAlbums', 'topShows', 'days', 'hours']) {
        for (final r in v[name] as List? ?? const []) {
          final key = name == 'topTracks' ? core.songKey(trackId: '${r['key']}') : '${r['key']}';
          if (key == null) continue;
          final old = (lists[name] ??= {})[key];
          lists[name]![key] = (key: key, plays: (old?.plays ?? 0) + (r['plays'] as int), ms: (old?.ms ?? 0) + (r['ms'] as int));
        }
      }
    }
    _ms = ms;
    _plays = plays;
    _history = history..sort((a, b) => b.at.compareTo(a.at));
    return {
      for (final e in lists.entries)
        e.key: e.value.values.toList()..sort((a, b) => e.key == 'days' || e.key == 'hours' ? int.parse(a.key).compareTo(int.parse(b.key)) : (b.plays != a.plays ? b.plays.compareTo(a.plays) : b.ms.compareTo(a.ms))),
    };
  }

  @override
  Widget build(BuildContext context) => Material(
    color: C.panel,
    child: SafeArea(
      bottom: false,
      child: FutureBuilder(
        future: _data,
        builder: (context, d) {
          final v = d.data;
          final songs = [for (final t in v?['topTracks'] ?? const <_Top>[]) if (store.byKey[t.key] != null) (store.byKey[t.key]!, t)];
          final recent = [for (final h in _history) if (store.byKey[h.track] != null) store.byKey[h.track]!];
          return ListView(
            padding: const EdgeInsets.fromLTRB(8, 8, 8, 32),
            children: [
              const Row(children: [BackButton(), Text('Listening stats', style: TextStyle(fontSize: 24, fontWeight: FontWeight.w700))]),
              Sideways(builder: (c) => SingleChildScrollView(
                controller: c,
                scrollDirection: Axis.horizontal,
                padding: const EdgeInsets.all(16),
                child: Row(
                  spacing: 8,
                  children: [
                    for (final (n, name) in const [(7, 'Week'), (28, '4 weeks'), (182, '6 months'), (365, 'Year'), (0, 'All time')])
                      FilterPill(name, on: _days == n, onTap: () => setState(() { _days = n; _data = _load(); })),
                  ],
                ),
              )),
              if (v == null)
                const Padding(padding: EdgeInsets.all(48), child: Center(child: CircularProgressIndicator()))
              else if (_ms == 0)
                const Padding(padding: EdgeInsets.all(48), child: Text('Nothing played in this time yet.', textAlign: TextAlign.center, style: TextStyle(color: C.dim)))
              else ...[
                Padding(
                  padding: const EdgeInsets.symmetric(horizontal: 16),
                  child: Wrap(spacing: 40, runSpacing: 16, children: [_Number(longTime(_ms), 'listened'), _Number('$_plays', 'plays'), _Number('${v['topArtists']?.length ?? 0}', 'artists')]),
                ),
                _Bars('Time of day', [for (var h = 0; h < 24; h++) (v['hours'] ?? const <_Top>[]).where((x) => x.key == '$h').firstOrNull?.ms ?? 0], (i) => '$i:00'),
                const _Title('Top songs'),
                for (final (i, (s, _)) in songs.take(10).indexed) SongRow(song: s, number: i + 1, onPlay: () => store.playSongs([for (final (x, _) in songs) x], index: i, from: 'Top songs')),
                const _Title('Top artists'),
                for (final (i, t) in (v['topArtists'] ?? const <_Top>[]).take(10).indexed)
                  ListTile(dense: true, leading: Text('${i + 1}', style: const TextStyle(color: C.dim, fontSize: 16)), title: Text(t.key, style: const TextStyle(fontSize: 16)), trailing: Text('${count(t.plays, 'play')} • ${longTime(t.ms)}', style: const TextStyle(color: C.dim))),
                if (v['topShows'] case final shows?) ...[
                  const _Title('Top podcasts'),
                  for (final (i, t) in shows.take(10).indexed)
                    if (podcasts.show(t.key) case final show?)
                      ListTile(dense: true, leading: Text('${i + 1}', style: const TextStyle(color: C.dim, fontSize: 16)), title: Text(show.title, style: const TextStyle(fontSize: 16)), trailing: Text('${count(t.plays, 'play')} • ${longTime(t.ms)}', style: const TextStyle(color: C.dim)), onTap: () => openAlbum(t.key)),
                ],
                const _Title('History'),
                for (final (i, s) in recent.take(50).indexed) SongRow(song: s, showAlbum: true, onPlay: () => store.playSongs(recent, index: i, from: 'History')),
              ],
            ],
          );
        },
      ),
    ),
  );
}

class _Title extends StatelessWidget {
  const _Title(this.text);
  final String text;
  @override
  Widget build(BuildContext context) => Padding(padding: const EdgeInsets.fromLTRB(16, 32, 16, 8), child: Text(text, style: const TextStyle(fontSize: 20, fontWeight: FontWeight.w700)));
}

class _Number extends StatelessWidget {
  const _Number(this.value, this.label);
  final String value;
  final String label;
  @override
  Widget build(BuildContext context) => Column(
    crossAxisAlignment: CrossAxisAlignment.start,
    children: [Text(value, style: const TextStyle(fontSize: 32, fontWeight: FontWeight.w800)), Text(label, style: const TextStyle(color: C.dim))],
  );
}

class _Bars extends StatelessWidget {
  const _Bars(this.title, this.ms, this.label);
  final String title;
  final List<int> ms;
  final String Function(int) label;
  @override
  Widget build(BuildContext context) {
    final top = ms.fold(1, (a, b) => a > b ? a : b);
    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        _Title(title),
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 16),
          child: SizedBox(
            height: 120,
            child: Row(
              crossAxisAlignment: CrossAxisAlignment.end,
              children: [
                for (var i = 0; i < ms.length; i++)
                  Expanded(
                    child: Tooltip(
                      message: '${label(i)}: ${longTime(ms[i])}',
                      child: Column(
                        mainAxisAlignment: MainAxisAlignment.end,
                        children: [
                          Container(height: 2 + 90 * ms[i] / top, margin: const EdgeInsets.symmetric(horizontal: 1), decoration: BoxDecoration(color: ms[i] == 0 ? C.raisedHover : C.accent, borderRadius: const BorderRadius.vertical(top: Radius.circular(2)))),
                          const SizedBox(height: 4),
                          SizedBox(height: 16, child: i % 6 == 0 ? OverflowBox(maxWidth: 40, child: Text(label(i), style: const TextStyle(fontSize: 11, color: C.dim))) : null),
                        ],
                      ),
                    ),
                  ),
              ],
            ),
          ),
        ),
      ],
    );
  }
}
