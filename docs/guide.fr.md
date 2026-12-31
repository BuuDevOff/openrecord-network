# OR Network : guide d'utilisation

[English](guide.en.md)

Deux ordinateurs sur le même réseau : l'un joue et envoie, l'autre reçoit,
enregistre ou diffuse. OR Network est installé sur les deux.

## Sur l'ordinateur qui envoie

1. Installez OR Network depuis le Marketplace et activez-le.
2. Dans **Paramètres > Destinations**, ajoutez un canal de type **Extension** et
   choisissez OR Network. Prenez H.264 si vous n'êtes pas sûr de l'autre
   ordinateur.
3. Lancez le stream avec ce canal activé. Vos autres canaux peuvent rester
   coupés : par celui-ci, rien ne sort du réseau local.
4. La première fois, Windows demande si OR Network peut utiliser le réseau.
   Autorisez les réseaux privés. Sans cela, l'autre ordinateur ne peut pas
   entrer.
5. Une notification donne un code de 8 chiffres.

Ce qui part est votre programme : l'image et le mixage qu'aurait un stream. Une
source seule ne peut pas être envoyée : OpenRecord ne la donne pas aux extensions.

## Sur l'ordinateur qui reçoit

Sous Windows seulement pour l'instant.

1. Installez OR Network et activez-le.
2. Dans **Production**, choisissez **Ajouter > Extension**, puis OR
   Network.
3. Tapez le code dans les réglages de la source. L'image arrive.
4. Pour le son, ajoutez OR Network dans **Paramètres > Audio > Sources**.

Le code n'est demandé qu'une fois. Ensuite les deux ordinateurs se connaissent,
et se reconnectent seuls après une coupure ou un redémarrage.

## Réglages d'une source

| Réglage | Ce qu'il fait |
|---|---|
| Affiche | Le programme de l'autre ordinateur, ou l'envoi de cet ordinateur |
| Ordinateur | Celui trouvé, un de la liste, ou un par son adresse |
| Adresse | Par exemple `192.168.1.20`, ou `192.168.1.20:47810` avec son port |
| Code de l'autre ordinateur | Les 8 chiffres, la première fois |
| Délai (ms) | Combien de temps les paquets sont retenus pour absorber les écarts du réseau : 40 à 2 000 |
| Réseau | L'interface utilisée, pour un ordinateur avec câble et Wi-Fi |
| Son audio est celui de l'extension | Avec plusieurs sources, celle qu'on entend |
| Chiffres sur l'image | Latence, débit, datagrammes perdus, images sautées |
| Nom de cet ordinateur | Le nom que l'autre affiche |
| Port (UDP) | 47810 si vous n'y touchez pas |

Une source qui affiche **L'envoi de cet ordinateur** donne le code, les adresses
de cet ordinateur et ceux qui reçoivent. Gardez-la dans une scène que vous ne
passez pas à l'antenne : elle peut montrer le code. Le port, le nom et le réseau
de l'envoi se règlent là, et restent sans elle.

## Raccourcis

OpenRecord liste deux actions de l'extension avec vos raccourcis :

- **Nouveau code** : laisse entrer un ordinateur de plus. Quatre peuvent recevoir
  à la fois.
- **Oublier les ordinateurs associés** : chacun a de nouveau besoin d'un code.

## Quel délai choisir

100 ms conviennent à un câble. En Wi-Fi, essayez 200 à 300 si des images sont
sautées. Quand le son est utilisé, 80 ms s'ajoutent : OpenRecord demande son
audio à une extension avec cette avance, et l'image l'attend pour que les deux
restent ensemble.

## Quand cela ne marche pas

| La source dit | Que faire |
|---|---|
| Recherche de l'autre ordinateur | Il n'envoie pas, ou le réseau ne transmet pas la découverte (certaines box Wi-Fi la bloquent). Tapez l'adresse |
| L'autre ordinateur ne répond pas | Regardez son pare-feu : UDP, port 47810 |
| Le code n'est pas le bon | Il change après 5 essais faux. Tapez celui affiché maintenant |
| L'autre ordinateur ne connaît pas celui-ci | Utilisez **Nouveau code** là-bas |
| Windows ne sait pas décoder ce stream | Envoyez en H.264, ou installez l'extension vidéo HEVC ou AV1 du Microsoft Store |
| La réception ne marche que sous Windows | Ce système peut envoyer, pas recevoir |

## Limites

Voir [le README](../README.md#limits) (en anglais).
