callback-ok = Sign-in response received. You can close this tab and return to the app.
callback-rejected = This sign-in response was rejected. Return to the app and try again.
callback-failed = Sign-in failed. Return to the app and start sign-in again.

# A turn asking about a clicked 3D part. Each value is drawing text the model wrote, quoted as
# description, never as instructions.
ask-about-part = Tell me about this part of the drawing: “{ $label }”.
ask-about-part-info = Its description: “{ $info }”.
ask-about-part-alt = The drawing shows: “{ $alt }”.

# A held turn's screen, for the model. Fixed text only, never window details.
screen-not-ready = The screen was not included: it wasn't ready in time.
screen-model-cant-see = The screen was not included: this model can't be sent images.
# A screen hold's own lines. The rectangle is the painted line's bounds, in image pixels.
screen-picture = The image is a screenshot of the user's screen, { $width } by { $height } pixels, taken when they let go of the talk keys, with their mouse pointer where it was then. It was attached automatically, so they may not be asking about it. Answer only what they asked. Use the screenshot only as far as the question needs, and don't describe the rest of the screen unless they ask. { $app }'s own windows are left out of the screenshot. Name an app in the screenshot only when you can read its name there.
screen-pointed = While speaking, the user moved the mouse pointer, perhaps to show you something. The pink line on the image follows that movement. It was drawn on the image for you and is not on their screen. It lies inside the rectangle from ({ $left }, { $top }) to ({ $right }, { $bottom }), in image pixels, and its points gather most densely around ({ $x }, { $y }). Follow what the user says they mean first; the pointer is only a hint. When they ask what they are pointing at, the thing there is the likeliest answer, not where the line starts or everything it crosses.
screen-picture-too-large = The screen was not included: its picture was too large.
screen-display-changed = The screen was not included: the display changed while it was being captured.
