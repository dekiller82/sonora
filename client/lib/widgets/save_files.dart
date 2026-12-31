import 'dart:async';
import 'dart:io';

import 'package:file_selector_platform_interface/file_selector_platform_interface.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';
import 'package:path_provider/path_provider.dart';

import '../pages/updates.dart' show megabytes;
import '../src/rust/api/downloads.dart' as core;
import '../src/rust/api/downloads.dart' show SaveName, SaveProgress;
import '../theme.dart';
import 'common.dart';

const _android = MethodChannel('sonora/files');

/// The files that are being saved. There is one job at a time.
class _Job extends ChangeNotifier {
  _Job(this.files);
  final List<SaveName> files;
  final failed = <(String, String)>[];
  int saved = 0;
  bool stopped = false, finished = false, visible = true;
  String now = '';
  SaveProgress progress = const SaveProgress(received: 0, total: 0);

  int get done => saved + failed.length;
  void changed() => notifyListeners();
  void stop() {
    stopped = true;
    core.stopSaving();
    changed();
  }

  String get result => [
    if (saved > 0 || failed.isEmpty) '${count(saved, 'file')} saved',
    if (failed.isNotEmpty) '${failed.length} failed',
    if (done < files.length) '${files.length - done} left out',
  ].join(', ');
}

_Job? _running;

/// Saves the original files of these songs in a folder that the person picks.
Future<void> saveFiles(List<String> keys, {String? folder}) => attempt(() async {
  if (_running case final job?) return _show(job);
  var files = await core.saveNames(keys: keys, folder: folder);
  if (files.isEmpty) return say('The server does not let you save these songs');
  final place = Platform.isAndroid ? await _android.invokeMethod<String>('pick') : await FileSelectorPlatform.instance.getDirectoryPathWithOptions(const FileDialogOptions(confirmButtonText: 'Save here'));
  if (place == null) return;

  final there = await _existing(place, files);
  var replace = false;
  if (there.isNotEmpty) {
    final answer = await _ask(there, files.length);
    if (answer == null) return;
    replace = answer;
    if (!replace) files = [for (final f in files) if (!there.contains(f.name)) f];
    if (files.isEmpty) return say('These files are all there already');
  }
  if (_running case final job?) return _show(job);
  final job = _running = _Job(files);
  unawaited(_show(job));
  final timer = Timer.periodic(const Duration(milliseconds: 250), (_) {
    job.progress = core.saveProgress();
    job.changed();
  });
  try {
    await _run(job, place, replace ? there : const {});
  } finally {
    timer.cancel();
    _running = null;
    job.finished = true;
    job.changed();
  }
  if (!job.visible) say(job.result);
});

String _path(String folder, String name) => [folder, ...name.split('/')].join(Platform.pathSeparator);

Future<Set<String>> _existing(String place, List<SaveName> files) async {
  if (Platform.isAndroid) {
    return (await _android.invokeListMethod<String>('existing', {'tree': place, 'names': [for (final f in files) f.name]}) ?? []).toSet();
  }
  return {for (final f in files) if (await FileSystemEntity.type(_path(place, f.name)) != FileSystemEntityType.notFound) f.name};
}

Future<void> _run(_Job job, String place, Set<String> replace) async {
  // Android only lets its own dialog write to the folder, so a file first arrives in the app.
  final cache = Platform.isAndroid ? Directory('${(await getTemporaryDirectory()).path}/save') : null;
  if (cache != null && await cache.exists()) await cache.delete(recursive: true);
  var inRow = 0;
  for (final f in job.files) {
    // Three in a row have the same cause, such as a full disk or a lost server.
    if (job.stopped || inRow == 3) break;
    job.now = f.name.split('/').last;
    job.progress = const SaveProgress(received: 0, total: 0);
    job.changed();
    try {
      if (cache != null) {
        final file = '${cache.path}/file';
        await core.saveSong(key: f.key, to: file, replace: true);
        if (job.stopped) break;
        await _android.invokeMethod<void>('put', {'tree': place, 'name': f.name, 'file': file, 'replace': replace.contains(f.name)});
      } else {
        await core.saveSong(key: f.key, to: _path(place, f.name), replace: replace.contains(f.name));
      }
      job.saved++;
      inRow = 0;
    } catch (e) {
      if (job.stopped) break;
      job.failed.add((job.now, e is PlatformException ? e.message ?? 'The file could not be saved.' : errorText(e)));
      inRow++;
    }
  }
  if (cache != null && await cache.exists()) await cache.delete(recursive: true);
}

/// Whether to replace the files that are there. Null cancels.
Future<bool?> _ask(Set<String> there, int all) => showDialog<bool>(
  context: rootNavigator.currentContext!,
  builder: (c) => AlertDialog(
    title: Text(there.length == 1 ? 'This file exists already' : '${there.length} files exist already'),
    content: Text([...there.take(5), if (there.length > 5) 'and ${there.length - 5} more'].join('\n')),
    actions: [
      TextButton(onPressed: () => Navigator.pop(c), child: const Text('Cancel')),
      if (all > 1) TextButton(onPressed: () => Navigator.pop(c, false), child: const Text('Skip')),
      FilledButton(onPressed: () => Navigator.pop(c, true), child: const Text('Replace')),
    ],
  ),
);

Future<void> _show(_Job job) async {
  job.visible = true;
  await showDialog<void>(
    context: rootNavigator.currentContext!,
    builder: (c) => ListenableBuilder(
      listenable: job,
      builder: (c, _) {
        final p = job.progress;
        final part = p.total > 0 ? (p.received / p.total).clamp(0.0, 1.0) : 0.0;
        return AlertDialog(
          title: Text(job.finished ? job.result : 'Saving ${job.files.length == 1 ? 'file' : 'file ${(job.done + 1).clamp(1, job.files.length)} of ${job.files.length}'}'),
          content: SizedBox(
            width: 400,
            child: SingleChildScrollView(
              child: Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  if (!job.finished) ...[
                    Text(job.now, maxLines: 2, overflow: TextOverflow.ellipsis),
                    const SizedBox(height: 16),
                    LinearProgressIndicator(value: (job.done + part) / job.files.length),
                    const SizedBox(height: 8),
                    Text(p.total > 0 ? '${megabytes(p.received)} of ${megabytes(p.total)}' : 'Starting', style: const TextStyle(color: C.dim)),
                  ],
                  for (final (name, why) in job.failed)
                    Padding(
                      padding: const EdgeInsets.only(top: 12),
                      child: Text.rich(TextSpan(text: '$name\n', children: [TextSpan(text: why, style: const TextStyle(color: C.dim))])),
                    ),
                ],
              ),
            ),
          ),
          actions: job.finished
              ? [FilledButton(onPressed: () => Navigator.pop(c), child: const Text('Close'))]
              : [
                  TextButton(onPressed: job.stopped ? null : job.stop, child: const Text('Cancel')),
                  TextButton(onPressed: () => Navigator.pop(c), child: const Text('Hide')),
                ],
        );
      },
    ),
  );
  job.visible = false;
}
