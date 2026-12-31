import 'dart:math';

import 'package:material_ui/material_ui.dart';

import '../src/rust/api/app.dart' as core;
import '../src/rust/api/app.dart' show ChapterView, PlayerView, SongView;
import '../state.dart';
import '../theme.dart';
import 'common.dart';
import 'player.dart';
import 'spoken.dart';

/// Chapter that plays at a position, or -1 before the first one.
/// The player can report a moment just before the place it jumped to.
int chapterAt(List<ChapterView> chapters, int ms) => chapters.lastIndexWhere((c) => c.startMs <= ms + 50);

/// Where "previous chapter" goes: to the start of this one, or to the one before when this one has just begun.
int? previousChapter(List<ChapterView> chapters, int ms) {
  final now = chapterAt(chapters, ms);
  if (now < 0) return null;
  return chapters[now > 0 && ms - chapters[now].startMs < 3000 ? now - 1 : now].startMs;
}

int? nextChapter(List<ChapterView> chapters, int ms) => chapters.elementAtOrNull(chapterAt(chapters, ms) + 1)?.startMs;

/// Opens the chapters of the song that plays, with the current one in view.
void showChapters(BuildContext context, SongView s) {
  final phone = isPhone(context);
  final now = chapterAt(s.chapters, store.positionNow());
  final body = Column(
    mainAxisSize: phone ? MainAxisSize.max : MainAxisSize.min,
    crossAxisAlignment: CrossAxisAlignment.start,
    children: [
      Padding(padding: const EdgeInsets.fromLTRB(16, 16, 16, 8), child: Text(s.spoken ? 'Chapters' : 'Tracklist', style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w700))),
      Flexible(child: SingleChildScrollView(controller: ScrollController(initialScrollOffset: max(0, now - 2) * (phone ? 48.0 : 40.0)), child: ChapterList(s))),
      const SizedBox(height: 8),
    ],
  );
  if (phone) return phoneSheet(context, body, tall: true);
  showDialog<void>(
    context: context,
    barrierColor: Colors.transparent,
    builder: (_) => Dialog(alignment: Alignment.bottomLeft, insetPadding: const EdgeInsets.fromLTRB(16, 16, 16, Sizes.playerBar + 8), child: SizedBox(width: 420, child: body)),
  );
}

/// Which chapter plays, with buttons for the one before and after it. Tap the name for the whole list.
class ChapterStrip extends StatelessWidget {
  const ChapterStrip(this.p, {super.key, this.large = false});
  final PlayerView p;
  final bool large;
  @override
  Widget build(BuildContext context) {
    final s = p.song!, all = s.chapters;
    final now = chapterAt(all, p.positionMs);
    final one = s.spoken ? 'chapter' : 'track';
    Widget jump(IconData icon, String name, int? Function(List<ChapterView>, int) to) => IconButton(
      tooltip: name,
      iconSize: large ? 28 : 18,
      color: C.text,
      style: large ? null : IconButton.styleFrom(fixedSize: const Size.square(20), minimumSize: Size.zero, padding: EdgeInsets.zero, tapTargetSize: MaterialTapTargetSize.shrinkWrap),
      onPressed: to(all, p.positionMs) == null
          ? null
          : () {
              final ms = to(all, store.positionNow());
              if (ms != null) core.seek(ms: ms);
            },
      icon: Icon(icon),
    );
    final buttons = [
      jump(Icons.chevron_left_rounded, 'Previous $one', previousChapter),
      jump(Icons.chevron_right_rounded, 'Next $one', nextChapter),
    ];
    final name = InkWell(
      onTap: () => showChapters(context, s),
      borderRadius: BorderRadius.circular(4),
      child: Padding(
        padding: EdgeInsets.symmetric(vertical: large ? 10 : 1),
        child: Text.rich(
          TextSpan(
            children: now < 0
                ? [TextSpan(text: count(all.length, one))]
                : [TextSpan(text: '${now + 1}/${all.length}  ', style: const TextStyle(color: C.dim, fontFeatures: [FontFeature.tabularFigures()])), TextSpan(text: all[now].title)],
          ),
          maxLines: 1,
          overflow: TextOverflow.ellipsis,
          style: TextStyle(fontSize: large ? 14 : 12, color: now < 0 ? C.dim : C.accent),
        ),
      ),
    );
    // The buttons keep their place when the name changes, so that they can be pressed several times.
    return Row(children: large ? [Expanded(child: name), ...buttons] : [...buttons, const SizedBox(width: 4), Flexible(child: name)]);
  }
}

/// Tracks inside a long mix, below its row on an album page.
class MixTracks extends StatelessWidget {
  const MixTracks(this.song, {super.key, required this.open, required this.onPlay});
  final SongView song;

  /// Whether the list starts open.
  final bool open;
  final void Function(int ms) onPlay;
  @override
  Widget build(BuildContext context) => Theme(
    data: Theme.of(context).copyWith(dividerColor: Colors.transparent),
    child: ExpansionTile(
      key: PageStorageKey('tracks ${song.key}'),
      dense: true,
      initiallyExpanded: open,
      tilePadding: const EdgeInsets.symmetric(horizontal: 16),
      leading: const Icon(Icons.toc_rounded, size: 20),
      title: Text('${count(song.chapters.length, 'track')} in this file', style: const TextStyle(fontSize: 14)),
      textColor: C.dim,
      collapsedTextColor: C.dim,
      iconColor: C.dim,
      collapsedIconColor: C.dim,
      children: [ChapterList(song, onPlay: onPlay)],
    ),
  );
}
