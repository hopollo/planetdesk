import 'package:flutter_test/flutter_test.dart';
import 'package:planetdesk/features/terminal/terminal_page.dart';

void main() {
  group('renderTerminalText', () {
    test('strips colour and cursor escape sequences', () {
      final raw = '\x1b[32mC:\\Users\x1b[0m>\r\n'
          '\x1b[1;1HMicrosoft Windows\r\n';
      expect(
        renderTerminalText(raw),
        'C:\\Users>\nMicrosoft Windows\n',
      );
    });

    test('strips OSC window titles', () {
      expect(renderTerminalText('\x1b]0;Administrator: cmd\x07hi'), 'hi');
    });

    test('keeps only the text after the last carriage return', () {
      // Progress bars rewrite the same line.
      expect(renderTerminalText('0%\r50%\r100%\ndone'), '100%\ndone');
    });

    test('keeps tabs and newlines, drops other control bytes', () {
      expect(renderTerminalText('a\tb\x07c\n'), 'a\tbc\n');
    });

    test('plain text passes through, with CRLF normalised', () {
      expect(renderTerminalText('dir\r\nfile.txt\r\n'), 'dir\nfile.txt\n');
    });
  });
}
