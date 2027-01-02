import type { FeatureDictionary } from "../types";

// "Play on TV" (api/screens.ts, views/Films.tsx, views/Media.tsx, components/gallery/GalleryViewer.tsx): the
// button that asks a screen in the house to play what is on screen here. One feature's words, because the button,
// its list of screens and its answer lines are the same thing wherever it appears.

const en = {
  cast: "Play on TV",
  choose: "Choose a screen",
  offline: "Offline",
  playing: "Playing on {name}.",
  opening: "Opening on {name}.",
  unreachable: "The screen did not answer.",
  unsupported: "It can't play this.",
  busy: "The screen is busy.",
  notFound: "The screen can't find it.",
  badRequest: "The screen did not take that.",
  // TC-C072: the button stays findable with nothing listed, so the press says what is missing and how to fix it.
  noTv: "No TV is set up for films yet",
  noTvDetail: "The TV needs the Vesta plugin with film playback.",
  checkAgain: "Check again",
  onAir: "On TV",
};

export const screens: FeatureDictionary<typeof en> = {
  en,
  it: {
    cast: "Riproduci sulla TV",
    choose: "Scegli uno schermo",
    offline: "Offline",
    playing: "In riproduzione su {name}.",
    opening: "Sto aprendo su {name}.",
    unreachable: "Lo schermo non ha risposto.",
    unsupported: "Non riesce a riprodurlo.",
    busy: "Lo schermo è occupato.",
    notFound: "Lo schermo non lo trova.",
    badRequest: "Lo schermo non ha accettato la richiesta.",
    noTv: "Non è ancora stata configurata una TV per i film",
    noTvDetail: "La TV ha bisogno del plugin Vesta con la riproduzione dei film.",
    checkAgain: "Controlla di nuovo",
    onAir: "In TV",
  },
  da: {
    cast: "Afspil på TV",
    choose: "Vælg en skærm",
    offline: "Offline",
    playing: "Spiller på {name}.",
    opening: "Åbner på {name}.",
    unreachable: "Skærmen svarede ikke.",
    unsupported: "Den kan ikke afspille det.",
    busy: "Skærmen er optaget.",
    notFound: "Skærmen kan ikke finde den.",
    badRequest: "Skærmen tog ikke imod det.",
    noTv: "Der er ikke sat en TV op til film endnu",
    noTvDetail: "TV'en skal bruge Vesta-pluginet med filmafspilning.",
    checkAgain: "Tjek igen",
    onAir: "På TV",
  },
};
