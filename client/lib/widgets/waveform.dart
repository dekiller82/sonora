import 'dart:async';
import 'dart:math';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../src/rust/api/app.dart' show PlayerView;
import '../state.dart';
import '../theme.dart';
import 'chapters.dart';
import 'common.dart';

final _waves = <String, Uint8List>{};

/// Seek bar that shows the loudness of the whole song. Drag or click to seek.
class WaveformSeekBar extends StatefulWidget {
  const WaveformSeekBar({super.key, this.height = 44, this.barWidth = 2, this.gap = 2, this.timesBelow = false});
  final double height;
  final double barWidth;
  final double gap;

  /// Phones show the times under the bar, and desktops beside it.
  final bool timesBelow;
  @override
  State<WaveformSeekBar> createState() => _WaveformSeekBarState();
}

class _WaveformSeekBarState extends State<WaveformSeekBar> with SingleTickerProviderStateMixin {
  Timer? _timer;
  late final AnimationController _grow = AnimationController(vsync: this, duration: Motion.waveIn);
  final _second = ValueNotifier<int>(0);

  /// How many bars are lit. Drawing happens only when this changes, which saves a lot of power.
  final _lit = ValueNotifier<int>(0);
  int _bars = 1;
  String? _key;
  Uint8List? _wave;
  double? _drag;
  double? _hover;

  /// The place under the pointer or finger, for the name of the chapter there.
  final _point = ValueNotifier<double?>(null);

  @override
  void initState() {
    super.initState();
    store.player.addListener(_playerChanged);
    _playerChanged();
  }

  @override
  void dispose() {
    store.player.removeListener(_playerChanged);
    _timer?.cancel();
    _grow.dispose();
    _second.dispose();
    _point.dispose();
    _lit.dispose();
    super.dispose();
  }

  PlayerView? get _player => store.player.value;
  List<core.ChapterView> get _chapters => _player?.song?.chapters ?? const [];
  int get _duration => _player?.durationMs ?? 0;

  void _playerChanged() {
    final p = _player;
    final moving = p != null && p.playing && !p.loading;
    if (moving != (_timer != null)) {
      _timer?.cancel();
      _timer = moving ? Timer.periodic(const Duration(milliseconds: 50), (_) => _update()) : null;
    }
    _update();
    if (p?.song?.key != _key) _load(p?.song?.key);
  }

  void _update() {
    final at = _drag ?? (_duration == 0 ? 0.0 : store.positionNow() / _duration);
    _second.value = (at * _duration).round() ~/ 1000;
    _lit.value = (at * _bars).round();
  }

  Future<void> _load(String? key) async {
    setState(() {
      _key = key;
      _drag = null;
      _wave = _waves[key];
    });
    if (_wave != null || key == null) {
      _grow.value = 1;
      return;
    }
    _grow.value = 0;
    try {
      final w = await core.waveform(key: key);
      if (_waves.length > 200) _waves.clear();
      _waves[key] = w;
      if (!mounted || _key != key) return;
      setState(() => _wave = w);
      _grow.forward();
    } catch (_) {
      // Without a waveform this is a plain seek bar, which still works.
    }
  }

  void _seek(double to) {
    if (_duration == 0) return;
    core.seek(ms: (to.clamp(0.0, 1.0) * _duration).round());
  }

  /// Where chapters begin, from 0 to 1. The start of the song needs no mark.
  List<double> _marks() => _duration == 0 ? const [] : [for (final c in _chapters) if (c.startMs > 0 && c.startMs < _duration) c.startMs / _duration];

  /// Tells which chapter a click would play.
  Widget _chapterName() => IgnorePointer(
    child: ValueListenableBuilder(
      valueListenable: _point,
      builder: (_, at, _) {
        final chapters = _chapters;
        final i = at == null ? -1 : chapterAt(chapters, (at * _duration).round());
        if (i < 0) return const SizedBox.shrink();
        return Align(
          alignment: Alignment(at! * 2 - 1, 0),
          child: Container(
            constraints: const BoxConstraints(maxWidth: 360),
            padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
            decoration: BoxDecoration(color: C.raised, borderRadius: BorderRadius.circular(4), boxShadow: const [BoxShadow(color: Colors.black54, blurRadius: 8)]),
            child: Text('${time((at * _duration).round())}  ${chapters[i].title}', maxLines: 1, overflow: TextOverflow.ellipsis, style: const TextStyle(fontSize: 12, color: C.text)),
          ),
        );
      },
    ),
  );

  void _step(int ms) => _seek((store.positionNow() + ms) / (_duration == 0 ? 1 : _duration));

  @override
  Widget build(BuildContext context) {
    final bar = LayoutBuilder(
      builder: (context, box) {
        double at(Offset p) => (p.dx / box.maxWidth).clamp(0.0, 1.0);
        _bars = (box.maxWidth / (widget.barWidth + widget.gap)).floor().clamp(1, 10000);
        scheduleMicrotask(() {
          if (mounted) _update();
        });
        return ValueListenableBuilder(
          valueListenable: _second,
          builder: (context, second, child) => Semantics(
            slider: true,
            label: 'Position in song',
            value: '${time(second * 1000)} of ${time(_duration)}',
            onIncrease: () => _step(10000),
            onDecrease: () => _step(-10000),
            child: child,
          ),
          child: MouseRegion(
            cursor: SystemMouseCursors.click,
            onHover: (e) => setState(() => _hover = _point.value = at(e.localPosition)),
            onExit: (_) => setState(() => _hover = _point.value = null),
            child: Stack(clipBehavior: Clip.none, children: [GestureDetector(
              behavior: HitTestBehavior.opaque,
              onTapUp: (d) => _seek(at(d.localPosition)),
              onHorizontalDragStart: (d) {
                _drag = at(d.localPosition);
                _update();
              },
              onHorizontalDragUpdate: (d) {
                _drag = _point.value = at(d.localPosition);
                _update();
              },
              onHorizontalDragCancel: () => _drag = _point.value = null,
              onHorizontalDragEnd: (_) {
                final to = _drag;
                _drag = _point.value = null;
                if (to != null) {
                  HapticFeedback.selectionClick();
                  _seek(to);
                }
              },
              child: RepaintBoundary(
                child: CustomPaint(
                  size: Size(box.maxWidth, widget.height),
                  painter: WaveformPainter(
                    wave: _wave,
                    lit: _lit,
                    grow: CurvedAnimation(parent: _grow, curve: Motion.enter),
                    hover: _hover,
                    marks: _marks(),
                    barWidth: widget.barWidth,
                    gap: widget.gap,
                  ),
                ),
              ),
            ), Positioned(left: 0, right: 0, bottom: widget.height + 4, child: _chapterName())]),
          ),
        );
      },
    );
    const style = TextStyle(fontSize: 12, color: C.dim, fontFeatures: [FontFeature.tabularFigures()]);
    final now = ValueListenableBuilder(
      valueListenable: _second,
      builder: (_, second, _) => Text(time(second * 1000), style: style, textAlign: TextAlign.right),
    );
    final total = Text(time(_duration), style: style);
    final beside = _duration < 3600000 ? 44.0 : 54.0; // hours need more room
    return ExcludeSemantics(
      excluding: _key == null,
      child: widget.timesBelow
          ? Column(
              mainAxisSize: MainAxisSize.min,
              children: [
                bar,
                const SizedBox(height: 6),
                Row(mainAxisAlignment: MainAxisAlignment.spaceBetween, children: [now, total]),
              ],
            )
          : Row(
              children: [
                SizedBox(width: beside, child: now),
                const SizedBox(width: 8),
                Expanded(child: bar),
                const SizedBox(width: 8),
                SizedBox(width: beside, child: total),
              ],
            ),
    );
  }
}

/// The average level behind each bar, from 0 to 1, with the tallest bar at full height.
List<double> waveBars(Uint8List? wave, int n) {
  final bars = List.filled(n, 0.0);
  if (wave == null || wave.isEmpty) return bars;
  var top = 0.0;
  for (var i = 0; i < n; i++) {
    final from = i * wave.length ~/ n, to = max(from + 1, (i + 1) * wave.length ~/ n);
    var sum = 0;
    for (var k = from; k < to; k++) {
      sum += wave[k];
    }
    top = max(top, bars[i] = sum / (to - from));
  }
  if (top > 0) {
    for (var i = 0; i < n; i++) {
      bars[i] /= top;
    }
  }
  return bars;
}

class WaveformPainter extends CustomPainter {
  WaveformPainter({
    required this.wave,
    required this.lit,
    required this.grow,
    required this.hover,
    required this.barWidth,
    required this.gap,
    this.marks = const [],
  }) : super(repaint: Listenable.merge([lit, grow]));
  final Uint8List? wave;
  final ValueListenable<int> lit;
  final Animation<double> grow;
  final double? hover;
  final double barWidth;
  final double gap;

  /// Places where a chapter begins, from 0 to 1.
  final List<double> marks;

  @override
  void paint(Canvas canvas, Size size) {
    final step = barWidth + gap;
    final n = (size.width / step).floor();
    if (n < 1) return;
    final done = Path(), rest = Path(), between = Path();
    final h = hover == null ? null : hover! * size.width;
    final bars = waveBars(wave, n);
    final starts = {for (final m in marks) (m * n).round()};
    for (var i = 0; i < n; i++) {
      if (starts.contains(i)) continue; // its line is drawn below
      final tall = (barWidth + (size.height - barWidth) * bars[i] * grow.value).clamp(barWidth, size.height);
      final left = i * step;
      final rect = RRect.fromLTRBR(left, (size.height - tall) / 2, left + barWidth, (size.height + tall) / 2, Radius.circular(barWidth / 2));
      final mid = left + barWidth / 2;
      // Between the playhead and the pointer, bars show what a click would skip.
      (i < lit.value ? done : (h != null && mid <= h ? between : rest)).addRRect(rect);
    }
    for (final i in starts) {
      canvas.drawRect(Rect.fromLTWH(i * step + barWidth / 2 - .5, 0, 1, size.height), Paint()..color = C.accent.withValues(alpha: i < lit.value ? 1 : .85));
    }
    canvas.drawPath(rest, Paint()..color = Colors.white.withValues(alpha: .3));
    canvas.drawPath(between, Paint()..color = Colors.white.withValues(alpha: .55));
    canvas.drawPath(done, Paint()..color = hover != null ? C.accent : Colors.white);
  }

  @override
  bool shouldRepaint(WaveformPainter old) =>
      old.wave != wave || old.hover != hover || old.barWidth != barWidth || old.gap != gap || !listEquals(old.marks, marks) || old.lit != lit;
}
