// Static page whose filename carries reserved punctuation (#5162): served at
// its canonically percent-encoded URL by both `zfb preview` and `zfb dev`.
export default function PunctuationPage() {
  return (
    <html lang="en">
      <head>
        <meta charset="utf-8" />
        <title>Punctuation</title>
      </head>
      <body>
        <h1>CROSS_MODE_PUNCT_SPACE_PLUS_MARKER</h1>
      </body>
    </html>
  );
}
