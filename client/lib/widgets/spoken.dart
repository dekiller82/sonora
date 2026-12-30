import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../src/rust/api/app.dart' show PlayerView, SongView;
import '../state.dart';
import '../theme.dart';
import 'common.dart';
import 'player.dart';

/// Jumps within an audiobook or podcast.
void skip(int seconds) => core.seek(ms: (store.positionNow() + seconds * 1000).clamp(0, store.player.value?.durationMs ?? 0));

String speedText(double v) => '${v.toStringAsFixed(2).replaceFirst(RegExp(r'\.?0+$'), '')}x';

/// Shows choices in a sheet on phones, and in a small window on desktops.
void _choose(BuildContext context, String title, Widget Function(BuildContext) body) {
  Widget content(BuildContext c) => Column(
    mainAxisSize: MainAxisSize.min,
    crossAxisAlignment: CrossAxisAlignment.start,
    children: [Padding(padding: const EdgeInsets.fromLTRB(16, 16, 16, 8), child: Text(title, style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w700))), Flexible(child: SingleChildScrollView(child: body(c))), const SizedBox(height: 8)],
  );
  if (isPhone(context)) return phoneSheet(context, Builder(builder: content));
  showDialog<void>(
    context: context,
    barrierColor: Colors.transparent,
    builder: (c) => Dialog(alignment: Alignment.bottomRight, insetPadding: const EdgeInsets.fromLTRB(16, 16, 16, Sizes.playerBar + 8), child: SizedBox(width: 320, child: content(c))),
  );
}

class SpeedButton extends StatelessWidget {
  const SpeedButton(this.p, {super.key});
  final PlayerView p;
  @override
  Widget build(BuildContext context) => TextButton(
    onPressed: () => _choose(context, 'Playback speed', (_) => const _SpeedPicker()),
    style: TextButton.styleFrom(foregroundColor: p.speed == 1 ? C.dim : C.accent, minimumSize: const Size(56, 40), padding: EdgeInsets.zero),
    child: Text(speedText(p.speed), semanticsLabel: 'Speed ${speedText(p.speed)}', style: const TextStyle(fontWeight: FontWeight.w700)),
  );
}

class _SpeedPicker extends StatefulWidget {
  const _SpeedPicker();
  @override
  State<_SpeedPicker> createState() => _SpeedPickerState();
}

class _SpeedPickerState extends State<_SpeedPicker> {
  double _speed = core.sound().speed;

  void _set(double v) {
    setState(() => _speed = v);
    final s = core.sound();
    attempt(() => core.setSound(sound: core.SoundView(crossfade: s.crossfade, level: s.level, bands: s.bands, speed: v)));
  }

  @override
  Widget build(BuildContext context) => Column(
    children: [
      Text(speedText(_speed), style: const TextStyle(fontSize: 32, fontWeight: FontWeight.w800)),
      Slider(
        value: _speed,
        min: .5,
        max: 3.5,
        divisions: 30,
        semanticFormatterCallback: speedText,
        onChanged: (v) => setState(() => _speed = double.parse(v.toStringAsFixed(1))),
        onChangeEnd: (_) => _set(_speed),
      ),
      Wrap(spacing: 8, children: [for (final v in const [.8, 1.0, 1.2, 1.5, 2.0]) IntrinsicWidth(child: FilterPill(speedText(v), on: _speed == v, onTap: () => _set(v)))]),
      const SizedBox(height: 8),
    ],
  );
}

/// Starts or stops the sleep timer. Shows the minutes left while it runs.
class SleepButton extends StatelessWidget {
  const SleepButton(this.p, {super.key, this.size = 20});
  final PlayerView p;
  final double size;
  @override
  Widget build(BuildContext context) {
    final left = p.sleepMs;
    final text = left == null ? 'Sleep timer' : 'Sleep timer: ${left < 0 ? _end(p) : '${(left / 60000).ceil()} min left'}';
    return IconButton(
      iconSize: size,
      tooltip: text,
      onPressed: () => sleepMenu(context, p),
      icon: Badge(
        isLabelVisible: left != null && left >= 0,
        backgroundColor: C.accent,
        textColor: C.onAccent,
        label: Text('${((left ?? 0) / 60000).ceil()}'),
        child: Icon(Icons.bedtime_outlined, color: left == null ? C.dim : C.accent),
      ),
    );
  }
}

String _end(PlayerView p) => (p.song?.chapters ?? const []).isNotEmpty ? 'End of chapter' : ((p.song?.spoken ?? false) ? 'End of this part' : 'End of song');

void sleepMenu(BuildContext context, PlayerView p) => _choose(
  context,
  'Stop playing after',
  (c) {
    void pick(VoidCallback run, String text) {
      Navigator.pop(c);
      run();
      say(text);
    }

    return Column(
      children: [
        for (final m in const [5, 10, 15, 30, 45, 60]) ListTile(dense: true, title: Text(m == 60 ? '1 hour' : '$m minutes'), onTap: () => pick(() => core.setSleep(minutes: m), 'Your sleep timer is set')),
        ListTile(dense: true, title: Text(_end(p)), onTap: () => pick(core.sleepAtEnd, 'Your sleep timer is set')),
        if (p.sleepMs != null) ListTile(dense: true, title: const Text('Turn off timer', style: TextStyle(color: C.accent)), onTap: () => pick(core.setSleep, 'The sleep timer is off')),
      ],
    );
  },
);

/// Buttons for audiobooks and podcasts.
class SpokenButtons extends StatelessWidget {
  const SpokenButtons(this.p, {super.key, this.large = false});
  final PlayerView p;
  final bool large;
  @override
  Widget build(BuildContext context) {
    Widget jump(int s, IconData arrow, String name) => IconButton(
      iconSize: large ? 40 : 26,
      color: C.text,
      tooltip: name,
      onPressed: () => skip(s),
      icon: Stack(alignment: Alignment.center, children: [Transform.flip(flipX: s > 0, child: Icon(arrow)), Padding(padding: EdgeInsets.only(top: large ? 5 : 3), child: Text('15', style: TextStyle(fontSize: large ? 11 : 7, fontWeight: FontWeight.w800, height: 1)))]),
    );
    return Row(
      mainAxisAlignment: large ? MainAxisAlignment.spaceBetween : MainAxisAlignment.center,
      spacing: large ? 0 : 8,
      children: [
        SpeedButton(p),
        jump(-15, Icons.replay_rounded, 'Back 15 seconds'),
        PlayButton(size: large ? 64 : 36, color: C.text, iconColor: Colors.black, playing: p.playing, onTap: togglePlay),
        jump(15, Icons.replay_rounded, 'Forward 15 seconds'),
        SizedBox(width: 56, child: SleepButton(p, size: large ? 28 : 20)),
      ],
    );
  }
}

/// Chapters of one file. The one that plays is lit.
class ChapterList extends StatelessWidget {
  const ChapterList(this.song, {super.key, this.onPlay});
  final SongView song;

  /// Starts the file at a position. Without it, the player only jumps, because the file plays already.
  final void Function(int ms)? onPlay;
  @override
  Widget build(BuildContext context) => ValueListenableBuilder(
    valueListenable: store.player,
    builder: (_, p, _) {
      final here = p?.song?.key == song.key;
      final now = here ? song.chapters.lastIndexWhere((c) => c.startMs <= p!.positionMs) : -1;
      return Column(
        children: [
          for (final (i, c) in song.chapters.indexed)
            ListTile(
              dense: true,
              selected: i == now,
              selectedColor: C.accent,
              leading: SizedBox(width: 24, child: i == now && p!.playing ? const Icon(Icons.volume_up_rounded, size: 18, color: C.accent) : Text('${i + 1}', textAlign: TextAlign.right, style: TextStyle(color: i == now ? C.accent : C.dim))),
              title: Text(c.title, style: const TextStyle(fontSize: 15)),
              trailing: Text(time((i + 1 < song.chapters.length ? song.chapters[i + 1].startMs : song.durationMs) - c.startMs), style: const TextStyle(color: C.dim)),
              onTap: () {
                if (here || onPlay == null) {
                  core.seek(ms: c.startMs);
                  core.setPlaying(on_: true);
                } else {
                  onPlay!(c.startMs);
                }
              },
            ),
        ],
      );
    },
  );
}

/// Name of the chapter that plays now.
String chapterNow(PlayerView p) => p.song?.chapters.where((c) => c.startMs <= p.positionMs).lastOrNull?.title ?? '';
