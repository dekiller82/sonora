import 'dart:async';

import 'package:flutter/foundation.dart';

import 'src/rust/api/app.dart' as core;
import 'src/rust/api/app.dart' show Picture;
import 'src/rust/api/podcasts.dart' as pod;
import 'src/rust/api/podcasts.dart';
import 'state.dart';

extension ShowPicture on ShowView {
  Picture? get picture => art.isEmpty ? null : Picture(server: server, art: art);
}

extension EpisodeKey on EpisodeView {
  String get id => song.key;
  bool get started => !played && positionMs > 0;
}

/// Shows and episodes for the interface. The core owns them, and this class mirrors it.
class PodcastStore extends ChangeNotifier {
  List<ShowView> all = [];
  List<EpisodeView> fresh = [];
  List<EpisodeView> going = [];
  List<EpisodeView> saved = [];
  List<EpisodeView> downloaded = [];

  /// Counts reloads, so that an open show knows when to read its episodes again.
  int version = 0;
  bool _open = false;
  bool _busy = false;
  bool _again = false;
  Timer? _wait;

  List<ShowView> get followed => [for (final s in all) if (s.followed) s];
  ShowView? show(String id) => all.where((s) => s.id == id).firstOrNull;

  /// Safe to call more than once.
  void open() {
    if (_open) return;
    _open = true;
    pod.podcastChanges().listen((_) => _soon());
    store.addListener(_soon); // servers, downloads and saved episodes
  }

  void _soon() => _wait ??= Timer(const Duration(milliseconds: 80), () {
    _wait = null;
    reload();
  });

  Future<void> reload() async {
    if (_busy) {
      _again = true;
      return;
    }
    _busy = true;
    try {
      final r = await Future.wait([for (final l in EpisodeList.values) pod.episodeList(list: l)]);
      all = await pod.shows();
      fresh = r[EpisodeList.new_.index];
      going = r[EpisodeList.continue_.index];
      saved = r[EpisodeList.saved.index];
      downloaded = r[EpisodeList.downloaded.index];
      version++;
      notifyListeners();
    } finally {
      _busy = false;
      if (_again) {
        _again = false;
        _soon();
      }
    }
  }

  void play(List<EpisodeView> list, int index, {String from = ''}) {
    // The next episodes follow, and a queue of a whole archive helps nobody.
    final part = list.skip(index).take(50);
    store.playingFrom = from;
    core.setShuffle(on_: false);
    core.play(keys: [for (final e in part) e.id], index: 0);
  }

  /// The directory answers with shows from the listener's country.
  Future<List<FoundShow>> search(String text) => pod.searchPodcasts(text: text, country: PlatformDispatcher.instance.locale.countryCode ?? 'US');
}

final podcasts = PodcastStore();
