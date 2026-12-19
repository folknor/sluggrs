I accept your COLR and color corrections. I consolidated the whole design
into notes/core-api-design.md. Read it in full and attack it as a whole -
this is the spec I will implement.

My decisions on the points you left open:
- COLRv0 one instance via the shared command blob format, admission
  validation instead of truncation, explicit limits, Overflow kept distinct.
- Color coverage policy: same supersample-below-16ppem as mono, no stem
  darkening. Accepted pixel change.
- Color contract: one working space per pipeline; host supplies foreground
  in working space; DECODE_PALETTE flag decodes palette and gradient stops
  with the exact sRGB EOTF; compositing in working space; glyph opacity as
  one final multiply. iced Web mode decodes foreground on CPU with the same
  EOTF instead of the shader's pow(2.2). Pixel changes accepted and
  re-approved.
- Scope: GPUI keeps emoji on sprites for now, agreed; the one-instance COLR
  is still worth it because it removes variable-length lowering from the
  core API and fixes the overlap-opacity and foreground bugs for iced.

Find anything in the document that is still wrong, contradictory, or
underspecified in a way that would make the implementation incorrect. If you
find nothing, say so plainly and state the mechanism in your own words so I
can check we agree on it, not just on the words.
