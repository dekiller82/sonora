import 'dart:async';

import 'package:flutter/rendering.dart';
import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../src/rust/api/app.dart' show SongView;
import '../state.dart';
import '../theme.dart';
import 'artwork.dart';
import 'common.dart';

class LyricLine {
  const LyricLine(this.at, this.text);

  /// Start in milliseconds, or null when the lyrics have no times.
  final int? at;
  final String text;
}

/// Reads plain text and the LRC format, where a line starts with one or more times.
List<LyricLine> parseLyrics(String text) {
  final time = RegExp(r'\[(\d+):(\d\d)(?:[.:](\d{1,3}))?\]');
  final timed = <LyricLine>[], plain = <LyricLine>[];
  var offset = 0;
  for (final raw in text.split(RegExp(r'\r?\n'))) {
    final tag = RegExp(r'^\[(\D\w*):(.*)\]\s*$').firstMatch(raw);
    if (tag != null) {
      if (tag[1]!.toLowerCase() == 'offset') offset = int.tryParse(tag[2]!.trim()) ?? 0;
      continue;
    }
    var rest = raw.trimLeft();
    final starts = <int>[];
    for (var m = time.matchAsPrefix(rest); m != null; m = time.matchAsPrefix(rest)) {
      starts.add(int.parse(m[1]!) * 60000 + int.parse(m[2]!) * 1000 + int.parse((m[3] ?? '0').padRight(3, '0')));
      rest = rest.substring(m.end).trimLeft();
    }
    // Times of single words are not shown.
    rest = rest.replaceAll(RegExp(r'<\d+:\d\d(?:[.:]\d{1,3})?>\s?'), '').trimRight();
    plain.add(LyricLine(null, rest));
    for (final s in starts) {
      timed.add(LyricLine(s, rest));
    }
  }
  if (timed.isEmpty) {
    while (plain.isNotEmpty && plain.last.text.isEmpty) {
      plain.removeLast();
    }
    return plain;
  }
  return [for (final l in timed) LyricLine((l.at! - offset).clamp(0, 1 << 30), l.text)]..sort((a, b) => a.at!.compareTo(b.at!));
}

/// Lyrics of the playing song on a background in the colour of its cover.
class LyricsView extends StatelessWidget {
  const LyricsView({super.key});
  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: store.player,
    builder: (_, p, _) {
      final s = p?.song;
      if (s == null) return const Center(child: Text('Play a song to see its lyrics', style: TextStyle(color: C.dim)));
      return CoverColor(
        picture: s.picture,
        builder: (_, color, child) => Material(color: color, child: child),
        child: _Lyrics(s, key: ValueKey(s.key)),
      );
    },
  );
}

class _Lyrics extends StatefulWidget {
  const _Lyrics(this.song, {super.key});
  final SongView song;
  @override
  State<_Lyrics> createState() => _LyricsState();
}

class _LyricsState extends State<_Lyrics> {
  late Future<String> _text = core.lyrics(key: widget.song.key);
  List<LyricLine> _lines = [];
  List<GlobalKey> _keys = [];
  int _now = -1;
  Timer? _next;
  DateTime _touched = DateTime(0);

  @override
  void initState() {
    super.initState();
    _load();
    store.player.addListener(_follow);
  }

  @override
  void dispose() {
    store.player.removeListener(_follow);
    _next?.cancel();
    super.dispose();
  }

  Future<void> _load() async {
    try {
      final lines = parseLyrics(await _text);
      if (!mounted) return;
      _keys = [for (final _ in lines) GlobalKey()];
      setState(() => _lines = lines);
      WidgetsBinding.instance.addPostFrameCallback((_) => _follow());
    } catch (_) {
      // The builder below shows the problem.
    }
  }

  void _follow() {
    _next?.cancel();
    if (!mounted || _lines.isEmpty || _lines.first.at == null) return;
    final at = store.positionNow();
    final i = _lines.lastIndexWhere((l) => l.at! <= at);
    if (i + 1 < _lines.length && (store.player.value?.playing ?? false)) {
      _next = Timer(Duration(milliseconds: _lines[i + 1].at! - at + 5), _follow);
    }
    if (i == _now) return;
    setState(() => _now = i);
    // Leave the page where it is while someone reads ahead.
    if (i < 0 || DateTime.now().difference(_touched).inSeconds < 4) return;
    final c = _keys[i].currentContext;
    if (c != null) Scrollable.ensureVisible(c, alignment: .35, duration: Motion.playerOpen, curve: Motion.standard);
  }

  @override
  Widget build(BuildContext context) {
    final phone = isPhone(context), side = phone ? 24.0 : 48.0;
    return FutureBuilder(
      future: _text,
      builder: (context, r) {
        if (r.connectionState != ConnectionState.done) return const Center(child: CircularProgressIndicator(color: C.text));
        if (r.hasError) {
          return Center(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              spacing: 12,
              children: [
                const Text('The lyrics could not be loaded.'),
                OutlinedButton(
                  onPressed: () {
                    setState(() => _text = core.lyrics(key: widget.song.key));
                    _load();
                  },
                  child: const Text('Try again'),
                ),
              ],
            ),
          );
        }
        if (_lines.isEmpty) return const Center(child: Text('No lyrics found for this song', style: TextStyle(fontSize: 18, fontWeight: FontWeight.w700)));
        return NotificationListener<UserScrollNotification>(
          onNotification: (n) {
            if (n.direction != ScrollDirection.idle) _touched = DateTime.now();
            return false;
          },
          child: SingleChildScrollView(
            padding: EdgeInsets.fromLTRB(side, phone ? 24 : 72, side, 200),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.stretch,
              children: [
                for (final (i, l) in _lines.indexed)
                  _Line(l, key: _keys[i], state: l.at == null ? 0 : (i - _now).sign, size: phone ? 24 : 32),
              ],
            ),
          ),
        );
      },
    );
  }
}

class _Line extends StatelessWidget {
  const _Line(this.line, {super.key, required this.state, required this.size});
  final LyricLine line;

  /// Below 0 for lines already sung, 0 for the current one, above 0 for the rest.
  final int state;
  final double size;
  @override
  Widget build(BuildContext context) {
    final timed = line.at != null;
    final text = Padding(
      padding: const EdgeInsets.symmetric(vertical: 8),
      child: AnimatedDefaultTextStyle(
        duration: Motion.hover,
        style: TextStyle(fontFamily: 'Figtree', fontSize: size, height: 1.25, fontWeight: FontWeight.w700, color: state == 0 ? C.text : (state < 0 ? const Color(0xb3ffffff) : const Color(0x73ffffff))),
        child: Text(line.text.isEmpty ? (timed ? '♪' : '') : line.text),
      ),
    );
    if (!timed) return text;
    return MouseRegion(
      cursor: SystemMouseCursors.click,
      child: GestureDetector(behavior: HitTestBehavior.opaque, onTap: () => core.seek(ms: line.at!), child: text),
    );
  }
}

/// Lets the button in the player bar show whether the lyrics are open.
final lyricsOpen = ValueNotifier(false);

/// Lyrics in the middle of the window, on desktops.
class LyricsPage extends StatefulWidget {
  const LyricsPage({super.key});
  @override
  State<LyricsPage> createState() => _LyricsPageState();
}

class _LyricsPageState extends State<LyricsPage> {
  void _set(bool on) => WidgetsBinding.instance.addPostFrameCallback((_) => lyricsOpen.value = on);
  @override
  void initState() {
    super.initState();
    _set(true);
  }

  @override
  void dispose() {
    _set(false);
    super.dispose();
  }

  @override
  Widget build(BuildContext context) => const LyricsView();
}

void toggleLyrics() => lyricsOpen.value ? pages.currentState?.maybePop() : openPage(const LyricsPage());
