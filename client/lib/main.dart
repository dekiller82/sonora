import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import 'media_session.dart';
import 'pages/servers.dart';
import 'pages/sign_in.dart';
import 'pages/updates.dart';
import 'podcast_state.dart';
import 'shell.dart';
import 'src/rust/api/app.dart' as core;
import 'src/rust/frb_generated.dart';
import 'state.dart';
import 'theme.dart';
import 'widgets/common.dart';
import 'window_frame.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  LicenseRegistry.addLicense(() async* {
    yield LicenseEntryWithLineBreaks(['Figtree'], await rootBundle.loadString('fonts/OFL.txt'));
  });
  String? problem;
  try {
    await RustLib.init();
    await store.open();
    podcasts.open();
    if (Platform.isAndroid) await startMediaSession();
  } catch (e) {
    problem = errorText(e);
  }
  runApp(WindowFrame(child: SonoraApp(problem: problem)));
  if (problem != null) return;
  // The connections may have been cut while the app was in the background.
  AppLifecycleListener(onResume: core.reconnect);
  await watchLinks();
  watchAwayQuestion();
  await watchForUpdates();
}

class SonoraApp extends StatelessWidget {
  const SonoraApp({super.key, this.problem});
  final String? problem;
  @override
  Widget build(BuildContext context) => MaterialApp(
    title: 'Sonora',
    debugShowCheckedModeBanner: false,
    navigatorKey: rootNavigator,
    scaffoldMessengerKey: messenger,
    theme: sonoraTheme(),
    // A touch outside a text field ends typing. Android leaves the field active,
    // and the keyboard then comes back whenever a page or sheet above it closes.
    builder: (_, child) => Actions(
      actions: {EditableTextTapOutsideIntent: CallbackAction<EditableTextTapOutsideIntent>(onInvoke: (i) => i.focusNode.unfocus())},
      child: child!,
    ),
    home: problem != null
        ? Scaffold(body: Center(child: Text('Sonora could not start.\n$problem', textAlign: TextAlign.center)))
        : ListenableBuilder(listenable: store, builder: (_, _) => store.servers.isEmpty ? const WelcomePage() : const Shell()),
  );
}
